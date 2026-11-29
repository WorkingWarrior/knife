import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.Internal
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.TaskAction
import org.gradle.process.ExecOperations
import javax.inject.Inject

plugins {
    id("com.android.application") version "9.0.0"
}

val androidMinSdk = 31
val androidNdkVersion = "28.2.13676358"

// The APK takes the knife crate's version: 1.2.3 has the version code 10203.
val knifeManifest = rootProject.layout.projectDirectory.file("../knife/Cargo.toml")
val (major, minor, patch) = checkNotNull(
    Regex("""(?m)^version = \W(\d+)\.(\d+)\.(\d+)""").find(providers.fileContents(knifeManifest).asText.get()),
) { "no version in knife/Cargo.toml" }.destructured

android {
    namespace = "org.knifeengine.knife"
    compileSdk = 36
    ndkVersion = androidNdkVersion

    defaultConfig {
        applicationId = "org.knifeengine.knife"
        minSdk = androidMinSdk
        targetSdk = 35
        versionCode = major.toInt() * 10000 + minor.toInt() * 100 + patch.toInt()
        versionName = "$major.$minor.$patch"
        ndk.abiFilters += "arm64-v8a"
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

abstract class BuildKnifeArm64 : DefaultTask() {
    @get:Internal abstract val workspace: DirectoryProperty
    @get:Internal abstract val ndk: DirectoryProperty
    @get:Input abstract val platform: Property<Int>
    @get:OutputDirectory abstract val jniLibs: DirectoryProperty
    @get:Inject abstract val execOperations: ExecOperations

    @TaskAction
    fun build() {
        val output = jniLibs.get().asFile
        execOperations.exec {
            workingDir(workspace.get().asFile)
            environment("ANDROID_NDK_HOME", ndk.get().asFile.absolutePath)
            // The cdylib is requested here, so desktop builds keep producing only the executable.
            commandLine(
                "cargo", "ndk", "-t", "arm64-v8a", "--platform", platform.get().toString(),
                "-o", output.absolutePath, "rustc", "--locked", "--release", "-p", "knife", "--lib",
                "--crate-type", "cdylib",
            )
        }
        check(output.resolve("arm64-v8a/libknife.so").isFile) {
            "cargo-ndk did not produce arm64-v8a/libknife.so"
        }
    }
}

val rustWorkspace = rootProject.layout.projectDirectory.dir("..")
val buildKnifeArm64 = tasks.register<BuildKnifeArm64>("buildKnifeArm64") {
    workspace.set(rustWorkspace)
    ndk.set(androidComponents.sdkComponents.ndkDirectory)
    platform.set(androidMinSdk)
    jniLibs.set(layout.buildDirectory.dir("generated/knifeJniLibs"))
    inputs.property("ndkVersion", androidNdkVersion)
    inputs.files(fileTree(rustWorkspace) {
        include("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/**")
        listOf("kdu", "knife", "knife-audio", "knife-core", "knife-render").forEach { crate ->
            include("$crate/**")
        }
    }).withPathSensitivity(PathSensitivity.RELATIVE)
}

androidComponents.onVariants { variant ->
    variant.sources.jniLibs?.addGeneratedSourceDirectory(buildKnifeArm64, BuildKnifeArm64::jniLibs)
}

dependencies {
    implementation("androidx.appcompat:appcompat:1.7.1")
    // Keep the Java API in sync with the native GameActivity in android-activity 0.6.1.
    implementation("androidx.games:games-activity:4.4.0")
}
