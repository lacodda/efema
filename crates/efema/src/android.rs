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

#[cfg(target_os = "android")]
mod system;
#[cfg(target_os = "android")]
pub(crate) use system::{tls, try_lock};

/// On docs.rs, which builds this page for Linux: the one name of `jni` that
/// is part of what an app sees, without the crate no other system needs.
#[cfg(not(target_os = "android"))]
mod jni {
    pub mod errors {
        #[derive(Debug, thiserror::Error)]
        #[error("a call into Java failed")]
        pub struct Error;
    }
}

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
    /// The Java VM failed a call; what it said is `jni::errors::Error`, of the
    /// [`jni`](https://docs.rs/jni) crate.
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
    #[cfg(target_os = "android")]
    // SAFETY: what this function asks of its caller is what that one does.
    return unsafe { system::init(vm, context) };
    #[cfg(not(target_os = "android"))]
    {
        let _ = (vm, context);
        unreachable!("the module is built for another system only to be read about")
    }
}
