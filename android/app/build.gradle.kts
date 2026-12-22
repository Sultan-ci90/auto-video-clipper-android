plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.autoclipper.android"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.autoclipper.android"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildTypes {
        debug {
            isMinifyEnabled = false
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
