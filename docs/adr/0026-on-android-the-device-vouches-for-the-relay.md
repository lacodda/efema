# ADR 0026: On Android the device vouches for the relay, and the app introduces itself to it first

- Status: accepted
- Date: 2026-12-10

## Context

efema checks a relay's certificate against the platform's trust store, so a
relay behind a private authority is trusted once the person has installed
that authority on the device. On Windows, macOS, iOS and Linux the HTTP
client asks the system by itself. Built for Android, the same code compiles,
links, and panics in the middle of the first HTTPS request: there the
question goes to Java, through a component the app has to carry, and the
verifier has to be given the Java VM and the app's context before it is
asked. Nothing in the crate, its types or its documentation said so.

Two more things compiled for Android and did not work there:

- The state of a device is opened under a file lock. The standard library of
  the oldest Rust efema builds with answers `File::try_lock` on Android with
  "not supported", and no state opened.
- On a kernel older than Linux 3.17, which has no `getrandom`, the
  cryptography under TLS (aws-lc) waits before its first use until the
  kernel counts 256 bits of entropy. On the Android 7 emulator (Linux 3.10)
  the count stood between 27 and 128, and no HTTPS request got through in
  minutes; on Android 8 (Linux 3.18) the same app passed at once.

## Decision

1. **The device decides, as everywhere else.** On Android efema asks the
   system through `rustls-platform-verifier`, the verifier the HTTP client
   uses on every other platform, and an authority the person installed is
   trusted there too.
2. **`efema::android::init(vm, context)` introduces the app**, with raw
   pointers: what `ndk-context`, Tauri and any version of the `jni` crate can
   give. It keeps the application's context, not the activity's. It loads the
   Java component and makes it ready, so a build without the component,
   without its Kotlin library, or with R8 having taken it out fails at the
   app's start with that said - not at the first sync.
3. **Without `init` an HTTPS request fails with an error that names it.**
   efema puts a verifier of its own in front of the system's, which asks only
   once `init` has succeeded. To do that it builds the TLS configuration
   itself on Android, and hands it to the HTTP client - which also makes sure
   the copy of the verifier that is asked is the one that was introduced,
   whatever versions an app's lock file holds.
4. **The state is locked by `flock` itself on Android**, the call the standard
   library makes on Linux.
5. **Android 8 (API 26) is the oldest release efema is held to.** It links
   for API 24, and the guide says what happens on an older kernel.
6. **It is checked on a device.** CI runs the client's tests on an Android
   emulator, at the oldest API level held to and at a new one, and in an
   iOS simulator. An app (`examples/phone-check`) syncs over HTTPS with an
   authority installed as the person's own, and is refused by one that is
   not; the same app built without the component, and without the rule for
   R8, has to say what is missing.

## Alternatives

- **Certificates carried in the crate** (`webpki-roots`). Nothing to set up on
  Android. But a relay at home behind a private authority could never be
  reached, an authority the system stopped trusting would be trusted until
  the app's next release, and one app would trust differently on two of the
  same person's devices.
- **Read Android's certificate files from Rust.** They are plain files, an app
  may read them, and nothing would have to be set up. It would be a second
  trust store with rules of its own - which files count, since when, what the
  person has switched off - to be kept right against every release of Android,
  with a mistake in it meaning a server trusted that should not be.
- **Authorities given by the app** (`Relay::with_authority`). Solves the relay
  at home by having every app ask for a certificate, and is a setting where
  the system already has the answer.
- **Leave it to the documentation**, and let an app call
  `rustls-platform-verifier` itself. The version it calls has to be the one
  the HTTP client was built with, or the call goes to another copy; a missed
  call is a panic on some thread of the runtime.
- **Another cryptography on Android** (`ring`), which asks an old kernel for
  less. It would bring Android 7 back, and give every Android app with efema
  in it two providers of `rustls`: a library that asks for "the" provider
  then panics, until the app picks one. A few phones a decade old are not
  worth a panic in the others.
- **Refuse in `Relay::new`** when `init` has not been called. Louder, and it
  would make the order of two calls at an app's start matter, for an address
  that may never be asked.

## Consequences

- An Android app adds a Maven repository, two dependencies, a rule for R8 and
  one call: the guide [On a phone](https://lacodda.github.io/efema/guides/on-a-phone/)
  gives each, and a test holds it to what the checked app is built with.
- `efema` has four dependencies of its own on Android alone: `jni`, `libc`,
  `rustls` and `rustls-platform-verifier`. `rustls` has to stay the HTTP
  client's own version; another one is an error when a relay is made.
- A relay on the device itself, over plain HTTP, needs none of it.
- Hardware is not checked: the emulator is x86_64, and the aarch64 build is
  linked and not run.
