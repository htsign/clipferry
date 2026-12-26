plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
    alias(libs.plugins.aboutlibraries)
}

// 版は直下の Cargo.toml にだけ書く
val appVersion = file("../../Cargo.toml").readText()
    .lineSequence()
    .dropWhile { it.substringBefore('#').trim() != "[workspace.package]" }
    .drop(1)
    .takeWhile { !it.trimStart().startsWith("[") }
    .firstNotNullOfOrNull { Regex("""\s*version\s*=\s*"([^"]*)".*""").matchEntire(it)?.groupValues?.get(1) }
    ?: error("Cargo.toml の [workspace.package] に version = \"X.Y.Z\" がありません")
val (major, minor, patch) = Regex("""(\d{1,3})\.(\d{1,3})\.(\d{1,3})""").matchEntire(appVersion)
    ?.destructured?.toList()?.map(String::toInt)
    ?: error("Cargo.toml の version は X.Y.Z（数字 3 つ、それぞれ 999 以下）にしてください: $appVersion")

android {
    namespace = "jp.htsign.clipferry"
    compileSdk { version = release(37) { minorApiLevel = 2 } }

    defaultConfig {
        applicationId = "jp.htsign.clipferry"
        minSdk = 29
        // 37 以上にすると、LAN への接続に実行時の許可（ACCESS_LOCAL_NETWORK）が必要になる
        targetSdk = 36
        versionCode = major * 1_000_000 + minor * 1_000 + patch
        versionName = appVersion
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

aboutLibraries {
    // 通信の状態で中身が変わらないように、ライセンスの本文は config に置いたものだけを使う
    offlineMode = true
    collect { configPath = file("../config") }
}

// ライセンス一覧に欠けがあれば、ビルドを失敗させる
tasks.withType<com.mikepenz.aboutlibraries.plugin.AboutLibrariesTask>().configureEach {
    doLast {
        val root = groovy.json.JsonSlurper().parse(outputs.files.asFileTree.single { it.name == "aboutlibraries.json" }) as Map<*, *>
        val licenses = root["licenses"] as Map<*, *>
        val libraries = (root["libraries"] as List<*>).map { it as Map<*, *> }
        // config の JSON が壊れていてもプラグインはログを出すだけで、config にしか無い項目が一覧から消える
        check(libraries.any { it["uniqueId"] == "org.publicsuffix:public_suffix_list" }) {
            "一覧に Public Suffix List がありません。android/config の JSON の書式を直してください"
        }
        // 依存から外れたライブラリの項目は、name の無いまま一覧に残る
        val unused = libraries.filter { (it["name"] as String?).isNullOrBlank() }
        check(unused.isEmpty()) {
            "依存に無いライブラリの項目があります。android/config/libraries から消してください: " +
                unused.joinToString { "${it["uniqueId"]}" }
        }
        val template = Regex("<<var|<(year|yyyy|owner|copyright holders?|name of (author|copyright (holder|owner)))>|\\[(year|fullname)\\]", RegexOption.IGNORE_CASE)
        val bad = libraries.filter { library ->
            val declared = (library["licenses"] as List<*>).map { licenses[it] as Map<*, *> }
            val filled = declared.filterNot { (it["content"] as String?).isNullOrBlank() }
            // POM が指す本文の無いライセンスは、同じ spdxId の本文を config で足していれば通す
            declared.isEmpty() || filled.any { template.containsMatchIn(it["content"] as String) } ||
                !filled.map { it["spdxId"] }.containsAll(declared.map { it["spdxId"] })
        }
        check(bad.isEmpty()) {
            "ライセンスの本文が無いか雛形のままです。android/config の licenses と libraries に足してください: " +
                bad.joinToString { "${it["uniqueId"]} ${it["licenses"]}" }
        }
    }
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
