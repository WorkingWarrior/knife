# Knife on Android

The ARM64 debug APK runs Knife natively using winit GameActivity. It starts in landscape and reads game data from the app's private files directory.

## Build

Install JDK 17 or 21, Android SDK platform 36 and build tools 36.0.0, NDK `28.2.13676358`, Android platform-tools, CMake with Ninja or Make (for the bundled Opus library), and the Rust toolchain pinned by the repository. Set `ANDROID_HOME` to the SDK directory. If `ANDROID_SDK_ROOT` is set, point it to the same directory.

From the repository root, install the Rust target and `cargo-ndk`, then build the APK.

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
cd android
./gradlew :app:assembleDebug
```

Gradle compiles the optimized ARM64 Rust library, packages it with the GameActivity Java library and signs `android/app/build/outputs/apk/debug/app-debug.apk` using the local debug key.

## Install and provide game data

Prepare the extracted RomFS and Switch fonts described under [Game data](../README.md#game-data). Put `nintendo_udsg-r_std_003.bfttf` beside the game's archives in the extracted directory. Run these commands from the repository root and set `ROMFS` to the prepared directory on the host.

```bash
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
ROMFS=/path/to/prepared/romfs
adb shell run-as org.knifeengine.knife mkdir -p files/assets
set -o pipefail
tar -C "$ROMFS" -cf - . | adb shell -T run-as org.knifeengine.knife tar -xf - -C files/assets
adb shell am start -n org.knifeengine.knife/.KnifeActivity
```

The `tar` pipeline copies data directly into private storage; uninstalling the app deletes it, saves included. For Witch on the Holy Night, the HD pictures in `jallpachd.*` (about 12 GB) are optional: add `--exclude='./jallpachd.*'` after `tar -C "$ROMFS"` to leave them out and draw the standard ones. The optional `files/mod_assets` directory uses the same layout as `files/assets`. An optional `files/knife.ini` uses the desktop configuration syntax. `text-websocket` is desktop-only because the APK runs without Android network permissions. To copy a local configuration file, run the following.

```sh
adb shell -T 'run-as org.knifeengine.knife sh -c "cat > files/knife.ini"' < knife.ini
```

The default save file is `files/saves/savedata000` for Japanese Tsukihime, `files/saves/overseas/savedata000` for the overseas release, and `files/saves/witch/savedata000` for Witch on the Holy Night. You can export a save from the debug build with `adb exec-out`; for example, for Witch on the Holy Night use the following command.

```sh
adb exec-out run-as org.knifeengine.knife cat files/saves/witch/savedata000 > savedata000
```

To view Knife's Logcat output, including startup errors, run the following.

```sh
adb logcat -s Knife
```

## Tests on the device

The unit tests also run on an ARM64 device, including a comparison of the hardware and software movie decoders. With `ANDROID_NDK_HOME` set to the NDK, build them from the repository root.

```sh
cargo ndk -t arm64-v8a --platform 31 test --locked --release -p knife -p knife-audio --lib --no-run
```

Push the `knife-<hash>` and `knife_audio-<hash>` executables from `target/aarch64-linux-android/release/deps/` to `/data/local/tmp` with `adb push` and run them with `adb shell`. Set `KNIFE_TEST_MOVIE` to a pushed 1920x1080 movie to include the decoder comparison; without it that test returns early.

## Android implementation reference

TsukiPort commit `a4303b6832bfafbc139fe1c77b9d33697643a609` was used to compare the GameActivity/native library binding (`app/src/main/AndroidManifest.xml` and `engine/knife/src/lib.rs`) and the ARM64 NDK build (`.github/workflows/android-arm64.yml`). [TsukiPort source](https://github.com/Iruma-chi/knife-android-/tree/a4303b6832bfafbc139fe1c77b9d33697643a609)

The MediaCodec movie decoder (`knife/src/movie/android.rs`) and parts of the touch handling (`knife/src/ui/touch.rs` and `witch.rs`) are adapted from the files of the same names under `engine/knife/src` at that commit; comments in the sources mark them.
