plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "im.ferryman.phone"
    compileSdk = 35
    defaultConfig {
        applicationId = "im.ferryman.phone"
        minSdk = 30
        targetSdk = 35
        // build.sh passes the build number; the app updates itself when beastly has a higher one.
        versionCode = (System.getenv("FERRY_PHONE_VERSION") ?: "2").toInt()
        versionName = "1.0.$versionCode"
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
    buildFeatures {
        compose = true
        buildConfig = true
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2024.10.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.appcompat:appcompat:1.6.1")
    implementation("androidx.biometric:biometric:1.1.0")
    implementation("androidx.work:work-runtime-ktx:2.9.1")
    // Scans the pairing square with Google's own scanner: no camera permission for Ferry.
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")
    testImplementation("junit:junit:4.13.2")
    // Android's org.json is a stub off the phone; the real one for unit tests.
    testImplementation("org.json:json:20240303")
}
