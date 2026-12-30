---
title: On a phone
description: Build efema into an Android or iOS app - the two things Android needs before it trusts a relay over HTTPS, where the device's state belongs, and what to do when the app goes to the background.
---

The [`efema`](https://docs.rs/efema) crate is the same on a phone as on a
desktop: the same calls, the same seal, the same queue that keeps a change
until the relay has it. Everything in [Syncing an app](/efema/guides/syncing-an-app/)
holds as it stands. What a phone changes is around the library - who vouches
for the relay's certificate, where the device's state may lie, and what
happens to a sync when the person puts the phone away.

## What is checked

Every release of efema is built and run for phones, and so is every change
before it on the Android side:

| Target | What runs |
| --- | --- |
| `aarch64-linux-android` | built and linked into a library an app loads, with nothing switched off |
| `aarch64-apple-ios` | the same |
| Android 8 and 15 (API 26 and 35), on an emulator | the client's tests with a relay beside them - torn and silent connections, the queue, the state after a restart; and an app that syncs over HTTPS |
| iOS, in a simulator | the same tests, and the same sync over HTTPS |

The emulator is `x86_64` and the simulator runs on a Mac's processor: the
system is the real one, the hardware is not. Nothing here has been run over a
mobile network yet.

To build for either, the usual toolchain is enough - the NDK's `clang` as the
linker and the C compiler for Android, Xcode for iOS.

### Older than Android 8

The library links for API 24, and on Android 7 everything but HTTPS is seen
to work. HTTPS depends on the phone's kernel: before Linux 3.17 it has no
`getrandom`, and the cryptography under TLS
([aws-lc](https://github.com/aws/aws-lc)) then waits, before its first
connection, until the kernel counts 256 bits of entropy. On an emulator with
Android 7 and Linux 3.10 it does not get there in minutes: every request ends
as a connection that timed out. A phone in use gathers more than an emulator
at rest, and how long one takes has not been measured. Some phones updated to
Android 8 still run such a kernel; `adb shell uname -r` tells.

## Android: let it vouch for the relay

Over HTTPS, efema talks to a relay the device trusts - by the system's own
authorities, or by one the person installed. On Android only Java code can
ask the system that. So an app carries a small Java component that asks, and
introduces itself to it once, as it starts. Until then every request over
HTTPS fails and says so; nothing is sent.

### Carry the component

It belongs to [`rustls-platform-verifier`](https://github.com/rustls/rustls-platform-verifier#android),
which publishes it in a Maven repository of its own. In `settings.gradle.kts`:

```kotlin
dependencyResolutionManagement {
    repositories {
        google()
        mavenCentral()
        maven {
            url = uri("https://github.com/rustls/rustls-platform-verifier/raw/maven-archive/android-release-support/maven/")
            content { includeGroup("org.rustls") }
        }
    }
}
```

In the app's `build.gradle.kts`:

```kotlin
dependencies {
    implementation("org.rustls:rustls-platform-verifier:0.2.0")
    // The component is Kotlin and does not bring its library along.
    implementation("org.jetbrains.kotlin:kotlin-stdlib:2.4.21")
}
```

Its version is the one `Cargo.lock` has for `rustls-platform-verifier-android`.

R8 does not see what is called only from Rust, and takes it out of a release
build. Keep it, in the app's ProGuard rules:

```proguard
-keep, includedescriptorclasses class org.rustls.platformverifier.** { *; }
```

### Introduce the app

Call `efema::android::init` once, before the first sync, with the process's
Java VM and the app's context. In an app built with Tauri or
`android-activity`, the [`ndk-context`](https://docs.rs/ndk-context) crate
holds both:

```rust
#[cfg(target_os = "android")]
{
    let android = ndk_context::android_context();
    // SAFETY: the framework put the process's VM and a live context there.
    unsafe { efema::android::init(android.vm(), android.context())? };
}
```

In an app that calls its Rust from Kotlin or Java, hand the context over:

```rust
use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JObject};

/// `external fun start(context: Context)` of `com.example.notes.Sync`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_example_notes_Sync_start<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    context: JObject<'local>,
) {
    env.with_env(|env| -> Result<(), Box<dyn std::error::Error>> {
        let vm = env.get_java_vm()?.get_raw().cast();
        // SAFETY: this process's VM, and a context this call was given.
        Ok(unsafe { efema::android::init(vm, context.as_raw().cast())? })
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
```

Only the application's own context is kept, so an activity is not held on to.

### When a step is missing

| What the app sees | What is missing |
| --- | --- |
| `InitError::NoVerifier` from `init` | the component, its Kotlin library, or the rule that keeps R8 from taking them out; the message has Java's own word for it |
| `Error::Transport`, its source naming `efema::android::init` | the call itself |

Neither can be taken for a bad network twice: `init` fails on the first run
of a build that lacks the component, so let it fail loudly.

[`examples/phone-check`](https://github.com/lacodda/efema/tree/main/examples/phone-check)
is the whole of it in a minimal app - Gradle, one Java class and the Rust
behind it. It is what runs on the emulator, and it is also built with the
component and with the rule left out, to hold `init` to saying so.

## iOS: nothing to set up

iOS answers for a certificate without the app's help. Link the library, and
sync.

## A relay at home

A relay on a machine of one's own is often behind a certificate of a private
authority, such as the one Caddy makes with `tls internal`
([Behind a reverse proxy](/efema/guides/behind-a-reverse-proxy/)). The person
installs that authority on the phone, and efema trusts it from then on:

- **Android** - in the settings, under encryption and credentials, *Install a
  certificate*, *CA certificate*. efema takes the person's word for it
  whatever the app's network security configuration says about authorities
  they add.
- **iOS** - open the certificate, install it as a profile, and then turn on
  full trust for it under *General › About › Certificate Trust Settings*.
  Without the second step iOS does not trust it.

Both systems also ask the person before an app may reach a machine on the
local network:

- **Android 17** asks for apps that target API 37 or higher. Such an app
  declares [`ACCESS_LOCAL_NETWORK`](https://developer.android.com/privacy-and-security/local-network-permission)
  and requests it.
- **iOS** asks at the first connection, in the words of the app's
  `NSLocalNetworkUsageDescription`.

A relay reached by a public name over the internet needs neither.

## Where the state lives

`State` is one device: its identity, its cursors, and what waits to be sent.
`State::open` takes any path the app can write to and assumes nothing about
it, so the app picks one - in its own storage, and **out of the phone's
backups**. The state is several files side by side, so give it a directory of
its own:

- **Android** - one in `context.noBackupFilesDir`.
- **iOS** - one in the app's *Application Support*, with
  `isExcludedFromBackup` set on that directory.

A backup puts its files on the next phone. A state restored there makes two
phones one device: each takes the other's entries for its own (`entry.own`),
and a cursor restored without the app's data - or with older data - stands
past entries this phone never applied. Left out of the backup, the state
starts anew on the new phone: the app opens the stream with the passphrase,
reads it from the beginning, and sends what its own restored data has and the
stream lacks.

One process opens the state at a time. A widget, a share extension or a
service in a process of its own gets `Error::StateBusy` while the app has it
open; let one of them do the syncing. And on iOS keep it out of a container
shared between an app and its extensions: the state holds a lock on its file
for as long as it is open, and iOS ends an app it suspends while it holds a
lock on a file there.

The passphrase is slow to check by design, and a phone's processor makes it
slower. Ask once, then keep `client.key()` in the system's own store for
secrets - the Android Keystore, the iOS Keychain - and open with
`Secret::Key` from then on.

## When the app goes to the background

A phone stops an app soon after the person looks away, and may end it without
a word. Nothing that was pushed is lost by that: `push` writes each change to
the state, sealed, before it sends anything, and what did not go waits there
for the next `send`. What is left to the app is to spend the moments it has
well.

**As it leaves:**

- Push what has changed. Once `push` has begun to send, the changes are in
  the state.
- Stop waiting: drop the future of `wait`. A wait holds a connection open,
  the system closes it anyway, and an app that is stopped hears nothing on
  it.
- Let a send that has begun finish, if the system gives it time -
  `beginBackgroundTask` on iOS, a `WorkManager` job on Android. Cut short, it
  costs nothing: a batch the relay did not take goes again, and one it took
  lands once.

**While it is away**, when the system offers a moment - `WorkManager` with a
network constraint, a `BGAppRefreshTask` - `send`, then `pull`, apply and
`ack`. Both end by themselves when there is nothing left.

**As it comes back**, `send` and `pull` through the client the app already
has. Nothing is to be made again for having slept: efema reads from the
system how long the device was asleep, and

- a connection from before the sleep is not used again - the network may have
  dropped it without a word - so the first request connects anew;
- a request that was under way as the phone went to sleep is given up on
  within seconds of its waking, if nothing has moved on it for `efema::STALL`,
  the sleep counted. What it was sending waits in the state.

```rust
// On return to the foreground.
notes.send().await?;
// pull, apply, ack - and wait again.
```

What is left to the app is to notice that it is back, and to try once more
when that first `send` finds the network not up yet: a phone that has just
woken may take a few seconds to join one, and efema does not try again on its
own.

An app the system ended while it was away starts as it always does: with
`Secret::Key`, opening a stream takes no network and no time.

When the network changes under an app that stays in front - from Wi-Fi to
mobile - the request under way fails or falls silent, and the next one
connects anew. [When the network breaks](/efema/guides/syncing-an-app/#when-the-network-breaks)
has what happens to each change.

## Joining from a phone

Nobody types an access key on a phone. A device that syncs already shows an
invitation as a QR code, and the person types the passphrase:
[Adding a device](/efema/guides/adding-a-device/).

## Related

- [Syncing an app](/efema/guides/syncing-an-app/) - the library, call by call.
- [When something goes wrong](/efema/guides/when-something-goes-wrong/) - what
  a device sees, and what to do about it.
- [Behind a reverse proxy](/efema/guides/behind-a-reverse-proxy/) - HTTPS in
  front of a relay, with a private authority or a public one.
- [ADR 0026](https://github.com/lacodda/efema/blob/main/docs/adr/0026-on-android-the-device-vouches-for-the-relay.md) -
  why the app introduces itself, and what else was considered.
