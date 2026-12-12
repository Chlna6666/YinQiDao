# GitHub releases

## Weekly previews

The release workflow runs every Monday at 03:23 China Standard Time (Sunday
19:23 UTC). It compares the current commit with the most recently published
weekly or stable release. It skips packaging when the diff contains only
documentation, translations or other non-build files. Pushing to main does
not create a Nightly release. Manual dispatch uses the same change gate.

Weekly builds are prereleases for Windows x64 and Linux x64. They do not
use the Android production signing key.

## Stable three-platform release

1. Start with a clean checkout of the exact commit to release. Confirm that
   the Cargo version matches the intended Git tag, `vMAJOR.MINOR.PATCH`.
2. Build the Android ARM64 APK on a trusted Windows computer. Stage the
   matching built-in plugin archives first and set
   `YINQIDAO_REQUIRE_BUNDLED_PLUGINS=1`. Run
   `packaging/android/build.ps1 -Abi arm64-v8a -Release` with its SDK, NDK,
   JDK, keystore, alias and pinned certificate parameters. Set signing
   passwords in the process environment, not in shell arguments.
3. Create an unpublished GitHub Release draft for the intended tag and
   attach both `YinQiDao-android-arm64-v8a.apk` and its `.sha256` file.
   Push the release tag only after the draft assets are present.
4. The tag workflow checks the APK's package, version, ABI, certificate and
   checksum before compiling the desktop distributions. It publishes the
   draft only when Windows, Linux, Android and the plugin assets all verify.

The file `packaging/android/release-certificate.sha256` contains only the
public certificate fingerprint. Never commit private keys or passwords.
Keep an independent encrypted keystore backup and a separately accessible
password backup; a Windows account-bound password backup alone will not
survive loss of that account. Do not replace the signing identity between
releases: users need the same signing certificate for updates. A previously
installed debug APK cannot be upgraded in place to the differently signed
stable build.
