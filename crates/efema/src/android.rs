//! What Android asks of an app before it will talk to a relay.
//!
//! Over HTTPS a relay is trusted when the device trusts it: the system's own
//! authorities, and the ones the person installed, such as the private one
//! of a relay at home. On Android only Java code can ask the system that, so
//! an app does two things no other platform needs:
//!
//! 1. it ships the Java side of the question - the Android component of
//!    [`rustls-platform-verifier`], added to its Gradle build;
//! 2. it calls [`init`] once, as it starts, with its Java VM and its context.
//!
//! The guide [On a phone] has both, line by line. Until `init` has succeeded
//! every HTTPS request fails with an error that says so, and nothing is
//! sent; a relay on the device itself, over plain HTTP, needs neither.
//!
//! [`rustls-platform-verifier`]: https://github.com/rustls/rustls-platform-verifier#android
//! [On a phone]: https://lacodda.github.io/efema/guides/on-a-phone/

use std::ffi::c_void;
use std::fs::{File, TryLockError};
use std::io;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use jni::objects::{JClass, JClassLoader, JObject};
use jni::strings::JNIStr;
use jni::{Env, JavaVM, jni_sig, jni_str};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use rustls_platform_verifier::Verifier;

/// The class the system is asked through, in the component an app adds to
/// its Gradle build.
const VERIFIER_CLASS: &JNIStr = jni_str!("org.rustls.platformverifier.CertificateVerifier");

/// What a request says when the system cannot be asked yet.
const NOT_READY: &str =
    "this app has not called efema::android::init, and without it Android cannot be asked whether to trust a server";

/// Whether [`init`] has succeeded in this process.
static READY: AtomicBool = AtomicBool::new(false);

/// Why [`init`] did not succeed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum InitError {
    /// One of the pointers is null.
    #[error("the Java VM or the context is a null pointer")]
    Null,
    /// The app is built without the Android component of
    /// `rustls-platform-verifier`; or without the Kotlin library the
    /// component stands on; or R8 took either away, since what is named
    /// only from Rust looks unused to it. `said` is Java's word for it.
    #[error(
        "the app does not carry a working org.rustls.platformverifier.CertificateVerifier ({said}): add the Android component of rustls-platform-verifier and kotlin-stdlib to its Gradle build, and keep org.rustls.platformverifier.** from R8"
    )]
    NoVerifier {
        /// The exception, by its class and message.
        said: String,
    },
    /// The Java VM failed a call.
    #[error("the Java VM failed a call")]
    Java(#[from] jni::errors::Error),
}

/// Lets efema ask Android whether to trust a server. Call it once, as the
/// app starts, before the first sync over HTTPS; calling it again changes
/// nothing.
///
/// `vm` is the process's `JavaVM*`, and `context` a reference to an
/// `android.content.Context` of the app - an activity, a service or the
/// application. Only the application's own context is kept.
///
/// ```ignore
/// // `ndk-context` holds both in an app built with Tauri or android-activity.
/// let android = ndk_context::android_context();
/// unsafe { efema::android::init(android.vm(), android.context())? };
/// ```
///
/// # Errors
///
/// [`InitError::NoVerifier`] when the app is built without what this asks
/// through: no sync over HTTPS works until it is there.
///
/// # Safety
///
/// `vm` points to the process's Java VM, and `context` is a JNI reference -
/// local to the calling thread, or global - to a `Context`, valid for the
/// length of the call.
pub unsafe fn init(vm: *mut c_void, context: *mut c_void) -> Result<(), InitError> {
    if vm.is_null() || context.is_null() {
        return Err(InitError::Null);
    }
    // SAFETY: not null, and the process's Java VM by this function's contract.
    let vm = unsafe { JavaVM::from_raw(vm.cast()) };
    vm.attach_current_thread_for_scope(|env| {
        // SAFETY: a reference to a Context, valid for this call, by this
        // function's contract.
        let context = unsafe { JObject::from_raw(env, context.cast()) };
        // What is kept outlives the activity: kept itself, it would never be
        // let go of.
        let application = env
            .call_method(&context, jni_str!("getApplicationContext"), jni_sig!(() -> android.content.Context), &[])
            .and_then(|application| application.l());
        let application = caught(env, application)?;
        // There is none yet while the application itself is being made.
        let context = if application.is_null() { context } else { application };
        let loader = env
            .call_method(&context, jni_str!("getClassLoader"), jni_sig!(() -> java.lang.ClassLoader), &[])
            .and_then(|loader| loader.l());
        let loader = caught(env, loader)?;
        let loader = env.cast_local::<JClassLoader>(loader)?;

        // Loaded and made ready, not only found: a class whose Kotlin library
        // is missing is found, and fails on first use.
        let name = env.new_string(VERIFIER_CLASS.to_str())?;
        let class = JClass::for_name_with_loader(env, name, true, &loader);
        match caught(env, class) {
            Ok(_) => {}
            Err(jni::errors::Error::CaughtJavaException { name, msg, .. }) => {
                return Err(InitError::NoVerifier { said: format!("{name}: {msg}") });
            }
            Err(e) => return Err(e.into()),
        }
        rustls_platform_verifier::android::init_with_refs(
            env.get_java_vm()?,
            env.new_global_ref(context)?,
            env.new_global_ref(loader)?,
        );
        READY.store(true, Ordering::Release);
        Ok(())
    })
}

/// `result`, with a Java exception it left behind taken into the error: the
/// thread goes back to Java code that did not throw it.
fn caught<T>(env: &Env<'_>, result: Result<T, jni::errors::Error>) -> Result<T, jni::errors::Error> {
    if let Err(jni::errors::Error::JavaException) = result {
        env.exception_catch()?;
    }
    result
}

/// TLS that asks the system about every certificate.
///
/// Built here rather than by the HTTP client, which would ask in the same
/// words: what [`init`] introduced is this crate's own copy of the verifier,
/// and a copy nobody introduced panics in the middle of a request.
pub(crate) fn tls() -> ClientConfig {
    let provider = CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::aws_lc_rs::default_provider()));
    let verifier = Verifier::new(provider.clone()).expect("making the verifier on Android does nothing that fails");
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("the provider speaks the TLS versions rustls does")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Introduced(verifier)))
        .with_no_client_auth()
}

/// The system's verifier, asked only once [`init`] has introduced the app.
#[derive(Debug)]
struct Introduced(Verifier);

impl ServerCertVerifier for Introduced {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if !READY.load(Ordering::Acquire) {
            return Err(rustls::Error::General(NOT_READY.to_string()));
        }
        self.0.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// [`File::try_lock`], which the standard library of the oldest Rust this
/// crate builds with answers on Android with "not supported" - so no state
/// would ever open. The call is the one it makes on Linux.
pub(crate) fn try_lock(file: &File) -> Result<(), TryLockError> {
    // SAFETY: the descriptor is open for as long as `file` is borrowed.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    Err(if error.kind() == io::ErrorKind::WouldBlock { TryLockError::WouldBlock } else { TryLockError::Error(error) })
}
