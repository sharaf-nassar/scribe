plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

// The release key is handed over by environment, never by a file in the tree.
val releaseKeystore: String? = System.getenv("SCRIBE_ANDROID_KEYSTORE")

android {
    namespace = "dev.scribe.scribe_mobile"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        applicationId = "dev.scribe.scribe_mobile"
        minSdk = 26
        targetSdk = flutter.targetSdkVersion
        // Uses the version code from pubspec.yaml. When using split APKs, 1000 * ABI_VERSION
        // is added automatically by Flutter. (https://developer.android.com/studio/build/configure-apk-splits#configure-APK-versions)
        // You can force using the value of versionCode by specifying the `-P force-version-code-ignoring-abi=true`
        // flag during build.
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    signingConfigs {
        if (releaseKeystore != null) {
            create("release") {
                storeFile = file(releaseKeystore)
                storePassword = System.getenv("SCRIBE_ANDROID_KEYSTORE_PASSWORD")
                keyAlias = "scribe-mobile"
                // A PKCS12 store has one password for the store and its key.
                keyPassword = System.getenv("SCRIBE_ANDROID_KEYSTORE_PASSWORD")
            }
        }
    }

    buildTypes {
        // A build made to be tested installs beside the app, never over it.
        // A device test wipes its app's saved state first, which on a phone
        // someone uses is their saved computers and the identity those
        // computers approved.
        getByName("debug") { applicationIdSuffix = ".test" }
        getByName("profile") { applicationIdSuffix = ".test" }
        release {
            // Without the release key this is a development build and is signed
            // like one; dist/ci/build-android-apk.sh refuses to publish that.
            signingConfig =
                signingConfigs.getByName(if (releaseKeystore != null) "release" else "debug")
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}
