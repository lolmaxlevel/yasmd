![YASMD](assets/banner.png)

# YASMD

[Русская версия](README.ru.md)

Yet Another Steam Manifest Downloader is a Windows desktop app for managing a local game library. Import Steam manifests, download and update game files through the Steam CDN, and launch installed games.

## Build and run

YASMD requires Windows with DirectX 12 support and `curl.exe` on your PATH. To build it, install Rust 1.93 or later with the MSVC toolchain and Visual Studio Build Tools with the **Desktop development with C++** workload and Windows SDK.

Run these commands in PowerShell from the repository root.

```powershell
cargo build --release --locked
.\target\release\yasmd.exe
```

For a debug build, run `cargo run --locked` or launch `YASMD.cmd` after `cargo build --locked`. Run `cargo test --locked` to test the app.

For the Windows GNU toolchain, add the LLVM MinGW `bin` directory to your PATH and set the linker flags in the current PowerShell session before building.

```powershell
$env:RUSTFLAGS = "-C linker=ld.lld.exe -C linker-flavor=ld.lld -C link-self-contained=yes"
```

When launched from `target/debug` or `target/release`, YASMD stores its data in the repository root. For a standalone installation, copy `yasmd.exe` to a writable folder and run it there. YASMD creates the library, games and cache directories alongside the executable.

## Settings

English is the default interface language. To switch to Russian, open **Settings**, select **Русский** next to **Interface language**, and click **Save**. The change takes effect immediately and is saved in `engine/language`. YASMD also requests Steam search results, featured games and news in the selected language.

Enter your Hubcap and Ryuu API keys and click **Save**. YASMD stores the keys in Windows Credential Manager. If a key is missing, YASMD reads the corresponding environment variable, `YASMD_HUBCAP` or `YASMD_RYUU`.

When you import a manifest, YASMD stores depot keys from `addappid` in Windows Credential Manager. Reimport manifests for games you added before this feature was available. YASMD uses an anonymous session when the keys are available. To retrieve missing keys, enable **Request missing keys through Steam** in Settings (`YASMD_USE_ACCOUNT=1`) and confirm the QR code in the Steam mobile app. The session ends when the download finishes.

## Add a game

Enter a title, click **Search**, and select a result from the Steam Store. You can also enter an AppID directly. Choose Hubcap or Ryuu as the manifest source, or drag a `.lua` or `.st` file into the window. YASMD reads entries such as `addappid(123)` and `setManifestid(124, "1234567890123456789")` as data without executing the script.

## Download and update

YASMD keeps game records in `library`. During import and before downloading, it fetches public build information from `api.steamcmd.net`. Downloads require up-to-date build information and include public Windows depots, shared depots and selected DLC from the app's catalog. Steam checks access.

**Refresh manifest** updates the list of depots. **Download** and **Update** verify files and download the required data to `games/<AppID>` by default. Open **Downloads** at the bottom of the window to see the depot ID, transfer size, speed in MiB/s, overall progress and final result. You can also cancel the download there.

## Launch a game

**Open folder** opens the game directory. YASMD uses Steam metadata and installed files to identify the executable. If there are multiple candidates, choose one in **Launch settings**. YASMD stores the path relative to the game directory.

## Patches and recovery

Open **Patches** to configure gbe_fork. Select the DLLs, choose **Regular** or **Experimental**, and click **Install patch**. YASMD downloads the release from GitHub into `engine/gbe_fork_cache`, backs up the original files and creates `steam_settings`.

For installed patches, you can update or revert the patch, edit settings, fetch Steam data and download controller layouts. Use the **Restore** tab to recover original DLLs and EXEs from existing backups.

## License and dependencies

YASMD is licensed under [GPL-2.0-or-later](LICENSE).

The [vendor/smd-core](vendor/smd-core) directory contains the source code of the [Steam Manifest Downloader](https://github.com/mcbabel/Steam-Manifest-Downloader) engine, version 2.0.3, based on commit `6b60ef43f7a0ddf205292685d96e8c17f633c076` and licensed under [GPL-2.0-or-later](vendor/smd-core/LICENSE). The engine includes [steam-vent](vendor/smd-core/vendor/steam-vent) version 0.5.0 under the [MIT license](vendor/smd-core/vendor/steam-vent/LICENSE).
