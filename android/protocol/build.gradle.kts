import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    alias(libs.plugins.kotlin.jvm)
    alias(libs.plugins.kotlin.serialization)
}

java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}
kotlin { compilerOptions { jvmTarget = JvmTarget.JVM_17 } }

dependencies {
    api(libs.coroutines.core)
    implementation(libs.serialization.json)
    implementation(libs.okhttp)
    implementation(libs.zxing)
    testImplementation(libs.kotlin.test)
}

tasks.test {
    useJUnitPlatform()
    // Windows 版と同じ Rust 実装を相手にするテスト。指定がなければ省く
    for (name in listOf("CLIPFERRY_PEER", "CLIPFERRY_TEST_RELAY")) {
        val v = providers.environmentVariable(name).getOrElse("")
        environment(name, v)
        inputs.property(name, v)
    }
    testLogging { events("passed", "failed", "skipped"); exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL }
}
