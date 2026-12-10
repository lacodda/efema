// The phone check as an app: what `cargo build` made, behind one Java class.
// What an app needs to carry for efema is here as the guide gives it
// (docs/src/content/docs/guides/on-a-phone.md), and the build is minified,
// as a release is.

plugins {
    id("com.android.application") version "9.5.3"
}

// The component's version goes with the Rust crate's, so it is read from the
// lock file rather than written twice.
val verifierVersion = Regex("name = \"rustls-platform-verifier-android\"\\s+version = \"([^\"]+)\"")
    .find(file("../../../Cargo.lock").readText())!!.groupValues[1]

// `-Pwithout=component`, `-Pwithout=kotlin` and `-Pwithout=keep` build the
// app with a step of the guide left out: the check then holds efema to
// saying so.
val without = providers.gradleProperty("without").orNull

// What CI puts beside the build: the library, and the certificates.
val parts = file("../../../target/phone-check")
layout.buildDirectory = parts.resolve("build-${without ?: "whole"}")

android {
    namespace = "io.github.lacodda.efema.check"
    compileSdk = 36

    defaultConfig {
        applicationId = "io.github.lacodda.efema.check"
        minSdk = 26
        targetSdk = 36
    }

    sourceSets.getByName("main") {
        jniLibs.srcDir(parts.resolve("jniLibs"))
        assets.srcDir(parts.resolve("assets"))
    }

    buildTypes.getByName("release") {
        // R8 sees the missing Kotlin library itself, and builds nothing.
        isMinifyEnabled = without != "kotlin"
        proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
        if (without != "keep") proguardFiles("keep.pro")
        signingConfig = signingConfigs.getByName("debug")
    }
}

dependencies {
    if (without != "component") implementation("org.rustls:rustls-platform-verifier:$verifierVersion")
    if (without != "kotlin") {
        implementation("org.jetbrains.kotlin:kotlin-stdlib:2.4.21")
    }
}
