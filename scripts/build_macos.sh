#!/usr/bin/env bash
# Build the two Rust executables and assemble an Apple Silicon application.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
target=aarch64-apple-darwin
version="$(awk -F'"' '/^version = / { print $2; exit }' Cargo.toml)"
dist="$root/../dist"
cargo_version="$version"
build=1 sign=1 package=1 icon=1
while (($#)); do
    case "$1" in
        --version) version="$2"; shift ;;
        --dist) dist="$2"; shift ;;
        --skip-build) build=0 ;;
        --skip-sign) sign=0; package=0 ;;
        --no-package) package=0 ;;
        --no-icon) icon=0 ;;
        -h|--help)
            echo "Usage: $0 [--dist DIR] [--version X.Y.Z] [--skip-build] [--skip-sign] [--no-package] [--no-icon]"
            exit 0 ;;
        *) echo "Unknown option $1" >&2; exit 2 ;;
    esac
    shift
done
[[ "$(uname -s)" == Darwin ]] || { echo 'macOS required' >&2; exit 1; }
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || exit 2
[[ "$version" == "$cargo_version" ]] || { echo "Version must match Cargo.toml" >&2; exit 2; }
if ((build)); then
    cargo build --locked --release --target "$target" --target-dir target --bin veyrasub --bin veyrasub-core
fi
mkdir -p "$dist"
dist="$(cd "$dist" && pwd)"
work="$(mktemp -d "$dist/build.XXXXXXXX")"
app="$work/VeyraSub.app"
bin="$app/Contents/MacOS"
res="$app/Contents/Resources"
mkdir -p "$bin" "$res/assets/fonts" "$res/assets/icons" "$res/licenses"
for name in veyrasub veyrasub-core; do
    install -m 755 "target/$target/release/$name" "$bin/$name"
    lipo -verify_arch arm64 "$bin/$name"
done
sed "s/{{VERSION}}/$version/g" scripts/Info.plist.template > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
cp assets/fonts/NotoSansSC-VF.ttf "$res/assets/fonts/"
cp assets/icons/app-*.png "$res/assets/icons/"
cp LICENSE README.md CHANGELOG.md "$res/"
cp licenses/{FONT_SOURCE.md,NotoSansSC-OFL.txt,Veyra-LocalizationPlus-GPL-3.0.txt,THIRD_PARTY_NOTICES.md,LICENSE-audfprint} "$res/licenses/"
if ((icon)); then
    icons="$work/AppIcon.iconset"
    mkdir -p "$icons"
    for size in 16 32 128 256 512; do
        cp "assets/icons/app-$size.png" "$icons/icon_${size}x${size}.png"
        sips -z "$((size*2))" "$((size*2))" assets/icons/app-512.png --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
    done
    iconutil -c icns "$icons" -o "$res/AppIcon.icns"
fi
if ((sign)); then
    codesign --force --sign - "$bin/veyrasub-core"
    codesign --force --sign - "$app"
    codesign --verify --deep --strict "$app"
fi
echo "$app"
if ((package)); then
    zip="$dist/VeyraSub-$version-macos-arm64.zip"
    [[ ! -e "$zip" && ! -e "$zip.sha256" ]] || { echo "Choose a new --dist directory" >&2; exit 1; }
    ditto -c -k --keepParent --norsrc "$app" "$zip"
    (cd "$dist" && shasum -a 256 "$(basename "$zip")" > "$zip.sha256")
    echo "$zip"
fi
