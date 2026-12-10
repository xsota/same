#!/usr/bin/env bash
# Packages a built `same` binary as SAME.app and produces the macOS release
# assets for one architecture:
#
#   same-macos-<arch>.dmg      new installs (SAME.app + /Applications link)
#   same-macos-<arch>.app.zip  in-app updates of SAME.app
#
# Usage:
#   scripts/package-macos.sh --target aarch64-apple-darwin [--bin PATH]
#                            [--version X.Y.Z] [--out DIR] [--skip-dmg]
#
# --bin defaults to target/<target>/release/same and --version to the
# workspace version in Cargo.toml.
#
# Signing: ad-hoc (`-`) unless MACOS_SIGN_IDENTITY names a certificate in the
# keychain (e.g. "Developer ID Application: ..."); with a real identity the
# hardened runtime and a secure timestamp are enabled so the result can be
# notarized later. No signing secret is read from the repository.
#
# The macOS-only steps (iconutil, codesign, hdiutil, ditto, lipo) are needed
# on macOS. Elsewhere set SAME_PACKAGE_DRY_RUN=1 to check the bundle layout
# with portable fallbacks (no signing, no DMG).
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
target=""
bin=""
version=""
out_dir="$repo_root/dist"
skip_dmg=0

while [ $# -gt 0 ]; do
  case "$1" in
    --target) target="$2"; shift 2 ;;
    --bin) bin="$2"; shift 2 ;;
    --version) version="$2"; shift 2 ;;
    --out) out_dir="$2"; shift 2 ;;
    --skip-dmg) skip_dmg=1; shift ;;
    -h|--help) sed -n '2,24p' "$0"; exit 0 ;;
    *) echo "Unknown argument: $1" >&2; exit 2 ;;
  esac
done

die() { echo "package-macos: $*" >&2; exit 1; }

case "$target" in
  aarch64-apple-darwin) arch="aarch64"; lipo_arch="arm64" ;;
  x86_64-apple-darwin) arch="x86_64"; lipo_arch="x86_64" ;;
  "") die "--target is required" ;;
  *) die "unsupported target: $target" ;;
esac

dry_run="${SAME_PACKAGE_DRY_RUN:-0}"
if [ "$(uname -s)" != "Darwin" ] && [ "$dry_run" != "1" ]; then
  die "must run on macOS (set SAME_PACKAGE_DRY_RUN=1 to check the layout elsewhere)"
fi
if [ "$dry_run" = "1" ]; then
  skip_dmg=1
fi

cargo_version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$repo_root/Cargo.toml" | head -n 1)"
[ -n "$cargo_version" ] || die "could not read the workspace version from Cargo.toml"
version="${version:-$cargo_version}"
[ "$version" = "$cargo_version" ] || die "version $version does not match Cargo.toml ($cargo_version)"
# CFBundleShortVersionString / CFBundleVersion accept only dotted integers.
short_version="${version%%[-+]*}"
echo "$short_version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' \
  || die "cannot derive a bundle version from $version"

bin="${bin:-$repo_root/target/$target/release/same}"
[ -f "$bin" ] || die "binary not found: $bin"

icon_dir="$repo_root/assets/brand/png"
bundle_id="rip.shark.same"
app_name="SAME"
base="same-macos-$arch"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
app="$work/$app_name.app"

echo "==> Assembling $app_name.app ($target, v$version)"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/same"
chmod 755 "$app/Contents/MacOS/same"

# --- Icon ------------------------------------------------------------------
iconset="$work/same.iconset"
mkdir -p "$iconset"
for spec in 16:16x16 32:16x16@2x 32:32x32 64:32x32@2x 128:128x128 \
            256:128x128@2x 256:256x256 512:256x256@2x 512:512x512 1024:512x512@2x; do
  px="${spec%%:*}"
  name="${spec#*:}"
  src="$icon_dir/same-icon-macos-$px.png"
  [ -f "$src" ] || die "missing icon source: $src"
  cp "$src" "$iconset/icon_$name.png"
done
icns="$app/Contents/Resources/same.icns"
if command -v iconutil >/dev/null 2>&1; then
  iconutil -c icns "$iconset" -o "$icns"
elif [ "$dry_run" = "1" ]; then
  # Portable fallback: an ICNS file is a list of (type, length, PNG) chunks.
  python3 - "$icon_dir" "$icns" <<'PY'
import struct, sys, pathlib
src, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
types = [("icp4", 16), ("icp5", 32), ("icp6", 64), ("ic07", 128), ("ic08", 256),
         ("ic09", 512), ("ic10", 1024), ("ic11", 32), ("ic12", 64), ("ic13", 256), ("ic14", 512)]
body = b""
for t, px in types:
    data = (src / f"same-icon-macos-{px}.png").read_bytes()
    body += t.encode() + struct.pack(">I", len(data) + 8) + data
out.write_bytes(b"icns" + struct.pack(">I", len(body) + 8) + body)
PY
else
  die "iconutil not found"
fi
[ -s "$icns" ] || die "icon generation failed"

# --- Info.plist --------------------------------------------------------------
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>$app_name</string>
	<key>CFBundleExecutable</key>
	<string>same</string>
	<key>CFBundleIconFile</key>
	<string>same</string>
	<key>CFBundleIdentifier</key>
	<string>$bundle_id</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>$app_name</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$short_version</string>
	<key>CFBundleVersion</key>
	<string>$short_version</string>
	<key>SAMEVersion</key>
	<string>$version</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.developer-tools</string>
	<key>LSMinimumSystemVersion</key>
	<string>10.15</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSSupportsAutomaticGraphicsSwitching</key>
	<true/>
	<key>NSHumanReadableCopyright</key>
	<string>Copyright (c) 2026 xsota</string>
</dict>
</plist>
PLIST

# --- Signing -----------------------------------------------------------------
identity="${MACOS_SIGN_IDENTITY:--}"
if command -v codesign >/dev/null 2>&1; then
  if [ "$identity" = "-" ]; then
    echo "==> Ad-hoc signing"
    codesign --force --sign - "$app"
  else
    echo "==> Signing with the configured identity"
    codesign --force --options runtime --timestamp --sign "$identity" "$app"
  fi
  codesign --verify --strict --verbose=2 "$app"
elif [ "$dry_run" != "1" ]; then
  die "codesign not found"
fi

# --- Verification ------------------------------------------------------------
echo "==> Verifying bundle"
for f in Contents/Info.plist Contents/MacOS/same Contents/Resources/same.icns; do
  [ -s "$app/$f" ] || die "missing $f"
done
[ -x "$app/Contents/MacOS/same" ] || die "Contents/MacOS/same is not executable"

if [ -x /usr/libexec/PlistBuddy ]; then
  plutil -lint "$app/Contents/Info.plist" >/dev/null
  pb() { /usr/libexec/PlistBuddy -c "Print :$1" "$app/Contents/Info.plist"; }
  [ "$(pb CFBundleIdentifier)" = "$bundle_id" ] || die "CFBundleIdentifier mismatch"
  [ "$(pb CFBundleShortVersionString)" = "$short_version" ] || die "CFBundleShortVersionString mismatch"
  [ "$(pb CFBundleExecutable)" = "same" ] || die "CFBundleExecutable mismatch"
fi

if command -v lipo >/dev/null 2>&1; then
  archs="$(lipo -archs "$app/Contents/MacOS/same")"
  [ "$archs" = "$lipo_arch" ] || die "binary architecture is '$archs', expected '$lipo_arch'"
fi

host_arch="$(uname -m)"
if [ "$(uname -s)" = "Darwin" ] && [ "$host_arch" = "$lipo_arch" ]; then
  reported="$("$app/Contents/MacOS/same" --version)"
  [ "$reported" = "same v$version" ] || die "binary reports '$reported', expected 'same v$version'"
else
  echo "    (skipping --version probe: host is $(uname -s)/$host_arch)"
fi

# --- Archives ----------------------------------------------------------------
mkdir -p "$out_dir"
# Absolute, since the zip fallback below runs from inside $work.
out_dir="$(cd "$out_dir" && pwd)"
zip_out="$out_dir/$base.app.zip"
dmg_out="$out_dir/$base.dmg"
rm -f "$zip_out" "$dmg_out"

echo "==> Creating $(basename "$zip_out")"
if command -v ditto >/dev/null 2>&1; then
  # ditto keeps permissions, symlinks and the code signature intact.
  ditto -c -k --keepParent "$app" "$zip_out"
else
  (cd "$work" && zip -qry --symlinks "$zip_out" "$app_name.app")
fi
listing="$(unzip -Z1 "$zip_out")"
for f in Contents/Info.plist Contents/MacOS/same Contents/Resources/same.icns; do
  printf '%s\n' "$listing" | grep -qx "$app_name.app/$f" || die "$f missing from $(basename "$zip_out")"
done
# The updater relies on the archive keeping the executable bit.
unzip -Zl "$zip_out" "$app_name.app/Contents/MacOS/same" | grep -Eq '^-rwx' \
  || die "Contents/MacOS/same is not executable inside $(basename "$zip_out")"

if [ "$skip_dmg" = "1" ]; then
  echo "    (skipping DMG)"
else
  echo "==> Creating $(basename "$dmg_out")"
  dmg_root="$work/dmg"
  mkdir -p "$dmg_root"
  ditto "$app" "$dmg_root/$app_name.app"
  ln -s /Applications "$dmg_root/Applications"
  # hdiutil occasionally fails with "Resource busy" on CI runners.
  ok=0
  for attempt in 1 2 3; do
    if hdiutil create -volname "$app_name" -srcfolder "$dmg_root" -fs HFS+ \
        -format UDZO -ov "$dmg_out"; then
      ok=1
      break
    fi
    echo "    hdiutil failed (attempt $attempt), retrying..." >&2
    sleep 5
  done
  [ "$ok" = "1" ] || die "hdiutil create failed"
  hdiutil verify "$dmg_out"
  mnt="$work/mnt"
  mkdir -p "$mnt"
  hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$dmg_out" >/dev/null
  dmg_ok=1
  [ -x "$mnt/$app_name.app/Contents/MacOS/same" ] || dmg_ok=0
  [ "$(readlink "$mnt/Applications" || true)" = "/Applications" ] || dmg_ok=0
  hdiutil detach "$mnt" >/dev/null || hdiutil detach -force "$mnt" >/dev/null || true
  [ "$dmg_ok" = "1" ] || die "DMG is missing $app_name.app or the Applications link"
  if [ "$identity" != "-" ]; then
    codesign --force --timestamp --sign "$identity" "$dmg_out"
  fi
fi

echo "==> Done"
ls -l "$out_dir"/"$base".*
