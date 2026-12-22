plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val appVersionCode = (project.findProperty("appVersionCode") as String?)?.toIntOrNull() ?: 1
val appVersionName = (project.findProperty("appVersionName") as String?)?.takeIf { it.isNotBlank() } ?: "0.1.0"
val persistentKeystoreFile = System.getenv("ANDROID_KEYSTORE_PATH")
    ?.takeIf { it.isNotBlank() }
    ?.let { file(it) }
    ?.takeIf { it.isFile }

android {
    namespace = "com.autoclipper.android"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.autoclipper.android"
        minSdk = 26
        targetSdk = 35
        versionCode = appVersionCode
        versionName = appVersionName
        buildConfigField(
            "String",
            "UPDATE_MANIFEST_URL",
            "\"https://github.com/Sultan-ci90/auto-video-clipper-android/releases/latest/download/version.json\"",
        )

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    if (persistentKeystoreFile != null) {
        signingConfigs {
            create("persistent") {
                storeFile = persistentKeystoreFile
                storePassword = System.getenv("ANDROID_KEYSTORE_PASS") ?: ""
                keyAlias = System.getenv("ANDROID_KEY_ALIAS") ?: ""
                keyPassword = System.getenv("ANDROID_KEY_PASS") ?: ""
            }
        }
    }

    buildTypes {
        debug {
            isMinifyEnabled = false
            if (persistentKeystoreFile != null) {
                signingConfig = signingConfigs.getByName("persistent")
            }
        }
        release {
            isMinifyEnabled = false
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    packaging {
        jniLibs {
            // Required so Android extracts lib*.so into nativeLibraryDir where
            // libffmpeg.so, libffprobe.so, and libpython.so can execute directly.
            useLegacyPackaging = true
            pickFirsts += listOf("lib/arm64-v8a/libc++_shared.so")
        }
    }

    buildFeatures {
        buildConfig = true
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.activity:activity-ktx:1.9.3")
    implementation("androidx.webkit:webkit:1.12.1")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")

    // Embedded Python + yt-dlp (with self-update support)
    implementation("io.github.junkfood02.youtubedl-android:library:0.18.1")
    implementation("io.github.junkfood02.youtubedl-android:common:0.18.1")

    // Termux-built FFmpeg/FFprobe ARM64 JNI bundle with isolated SONAMEs.
    // isTransitive = false prevents pulling Kotlin 2.2 / SDK 36 transitive deps.
    implementation("io.github.deniscerri:ytdlnis_packages.ffmpeg:9.0.2-1") {
        isTransitive = false
    }

    // ONNX Runtime for YuNet face detection (matches ort = 2.0.0-rc.10 / ORT 1.22.0)
    implementation("com.microsoft.onnxruntime:onnxruntime-android:1.22.0")
}
