plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

android {
    namespace = "jp.htsign.clipferry"
    compileSdk { version = release(37) { minorApiLevel = 2 } }

    defaultConfig {
        applicationId = "jp.htsign.clipferry"
        minSdk = 29
        // 37 以上にすると、LAN への接続に実行時の許可（ACCESS_LOCAL_NETWORK）が必要になる
        targetSdk = 36
        versionCode = 4
        versionName = "0.1.3"
    }

    signingConfigs {
        // 署名が変わると上書きインストールできないので、固定の鍵を使えるようにしてある（README 参照）
        val store = providers.environmentVariable("CLIPFERRY_KEYSTORE").orNull
        if (!store.isNullOrEmpty()) {
            create("release") {
                storeFile = file(store)
                storePassword = providers.environmentVariable("CLIPFERRY_KEYSTORE_PASSWORD").get()
                keyAlias = providers.environmentVariable("CLIPFERRY_KEY_ALIAS").getOrElse("clipferry")
                keyPassword = providers.environmentVariable("CLIPFERRY_KEY_PASSWORD").orNull
                    ?: providers.environmentVariable("CLIPFERRY_KEYSTORE_PASSWORD").get()
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures { compose = true; buildConfig = true }
    packaging { resources.excludes += "/META-INF/{AL2.0,LGPL2.1}" }
}

dependencies {
    implementation(project(":protocol"))
    implementation(libs.coroutines.android)
    implementation(libs.serialization.json)
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.material3)
    implementation(libs.activity.compose)
    implementation(libs.core.ktx)
    implementation(libs.camera.camera2)
    implementation(libs.camera.lifecycle)
    implementation(libs.camera.view)
    constraints {
        // ライブラリが古い版を連れてくることがある。古いままだと権限の問い合わせ（ActivityResult）が正しく動かない
        implementation(libs.fragment)
    }
}
