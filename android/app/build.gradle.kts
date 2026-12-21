import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import java.io.FileInputStream
import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val keystorePropsFile = rootProject.file("keystore.properties")
val keystoreProps = Properties()
val hasReleaseKeystore = keystorePropsFile.exists().also { exists ->
    if (exists) {
        FileInputStream(keystorePropsFile).use { keystoreProps.load(it) }
    }
}

android {
    namespace = "com.omnimedia.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.omnimedia.app"
        minSdk = 26
        targetSdk = 35
        versionCode = 15
        versionName = "2.0.1"

        // Universal APK supporting both modern 64-bit (arm64-v8a) and 32-bit (armeabi-v7a) Android devices
        ndk {
            abiFilters += listOf("arm64-v8a", "armeabi-v7a")
        }
    }

    splits {
        abi {
            isEnable = false
        }
    }

    signingConfigs {
        if (hasReleaseKeystore) {
            create("release") {
                storeFile = rootProject.file(keystoreProps.getProperty("storeFile"))
                storePassword = keystoreProps.getProperty("storePassword")
                keyAlias = keystoreProps.getProperty("keyAlias")
                keyPassword = keystoreProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            // Keep R8 minification OFF so dynamically loaded Mihon extension APKs (PathClassLoader)
            // can always resolve all `eu.kanade.tachiyomi.*` & Injekt host classes!
            isMinifyEnabled = false
            isShrinkResources = false
            signingConfig = if (hasReleaseKeystore) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
        }
    }

    compileOptions {
        isCoreLibraryDesugaringEnabled = true
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDirs("src/main/jniLibs")
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_17)
    }
}

val media3Version = "1.8.0"

dependencies {
    coreLibraryDesugaring("com.android.tools:desugar_jdk_libs_nio:2.1.5")

    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.documentfile:documentfile:1.0.1")
    implementation("androidx.preference:preference-ktx:1.2.1")

    // On-Device Mihon/Tachiyomi Extension Runtime Dependencies (including QuickJS & Gson)
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    implementation("com.squareup.okhttp3:okhttp-brotli:4.12.0")
    implementation("org.jsoup:jsoup:1.18.3")
    implementation("io.reactivex:rxjava:1.3.8")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.9.0")
    implementation("org.jetbrains.kotlinx:kotlinx-serialization-json:1.7.3")
    implementation("com.github.mihonapp:injekt:91edab2317")
    implementation("app.cash.quickjs:quickjs-android:0.9.2")
    implementation("com.google.code.gson:gson:2.11.0")

    // Embedded LibVLC 3.6.5 Cinema Engine (HEVC 10-bit / MKV / Smooth 4K Prefetch)
    implementation("org.videolan.android:libvlc-all:3.6.5")

    // Embedded Media3 1.8.0 Audio Engine + MediaSessionService (Spotify-style Dropdown Bar + Lossless FFmpeg Audio)
    implementation("androidx.media3:media3-exoplayer:$media3Version")
    implementation("androidx.media3:media3-exoplayer-hls:$media3Version")
    implementation("androidx.media3:media3-session:$media3Version")
    implementation("androidx.media3:media3-datasource-okhttp:$media3Version")
    implementation("androidx.media3:media3-common:$media3Version")
    implementation("org.jellyfin.media3:media3-ffmpeg-decoder:1.8.0+1")

    // Latest NewPipeExtractor v0.27.1 (Nov 2026 SABR & n-sig fixes, automatic fallback behind fast InnerTube cascade)
    implementation("com.github.teamnewpipe:NewPipeExtractor:v0.27.1")
}

val buildRustAndroid = tasks.register<Exec>("buildRustAndroid") {
    workingDir = rootProject.projectDir.parentFile
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-t", "armeabi-v7a",
        "--platform", "26",
        "-o", "android/app/src/main/jniLibs",
        "build", "--release", "--lib"
    )
}

tasks.named("preBuild") {
    dependsOn(buildRustAndroid)
}
