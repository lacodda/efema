//! The check as the app in `android/` calls it, with what only an Android
//! app has: a context, and a directory of its own.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, ensure};
use efema::State;
use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JObject, JString};

use crate::{Served, check, refused, whole};

/// `Check.run`: `passed`, or `failed` and why. `dir` is empty, and the app's.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_lacodda_efema_check_Check_run<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    context: JObject<'local>,
    dir: JString<'local>,
    certificates: JString<'local>,
) -> JString<'local> {
    env.with_env(|env| -> jni::errors::Result<JString<'local>> {
        let vm = env.get_java_vm()?.get_raw().cast();
        let dir = PathBuf::from(dir.try_to_string(env)?);
        let certificates = PathBuf::from(certificates.try_to_string(env)?);
        // SAFETY: the process's own VM, and a context this call was given.
        let init = || unsafe { efema::android::init(vm, context.as_raw().cast()) };
        let said = match run(init, &dir, &certificates) {
            Ok(()) => "passed".to_string(),
            Err(e) => format!("failed: {e:#}"),
        };
        env.new_string(said)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

fn run(init: impl Fn() -> Result<(), efema::android::InitError>, dir: &Path, certificates: &Path) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    runtime.block_on(async {
        let relay = dir.join("relay");
        std::fs::create_dir_all(&relay)?;
        let served = Served::start(&relay, certificates).await?;

        // Before the app has introduced itself: an error that says what to
        // do, where the system's verifier would have panicked.
        let early = State::open(dir.join("early.sqlite3"))?;
        let why = refused(served.at(served.trusted)?, &early).await?;
        ensure!(why.contains("efema::android::init"), "before init, the refusal says: {why}");

        init().map_err(|e| anyhow!("init: {}", whole(&e)))?;
        init().map_err(|e| anyhow!("init again: {}", whole(&e)))?;
        check(&served, dir).await
    })
}
