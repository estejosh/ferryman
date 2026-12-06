plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "im.ferryman.phone"
    compileSdk = 35
    defaultConfig {
        applicationId = "im.ferryman.phone"
        minSdk = 30
        targetSdk = 35
        versionCode = 1
        versionName = "0.1"
    }
    // Signed with the key build.sh keeps outside the repo, so an update installs over the
    // last one instead of asking Josh to uninstall (which would unpair the phone).
    signingConfigs {
        create("fleet") {
            storeFile = file(System.getenv("FERRY_PHONE_KEYSTORE") ?: "missing.keystore")
            storePassword = System.getenv("FERRY_PHONE_KEYSTORE_PASSWORD") ?: ""
            keyAlias = "ferry-phone"
            keyPassword = System.getenv("FERRY_PHONE_KEYSTORE_PASSWORD") ?: ""
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("fleet")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}

dependencies {
    implementation("androidx.appcompat:appcompat:1.6.1")
    implementation("androidx.biometric:biometric:1.1.0")
    implementation("androidx.work:work-runtime-ktx:2.9.1")
}
