#!/usr/bin/env bash
set -euo pipefail

# Pass the target binary explicitly when cross-compiling.
version=$1
platform=$2
arch=$3
binary="${4:-$(pwd)/target/release/capterm}"
test -x "$binary"
mkdir -p dist
dist="$(pwd)/dist"
work=$(mktemp -d)
mount="$work/mounted"
mounted=false
cleanup() {
    if "$mounted"; then
        hdiutil detach "$mount"
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT

copy_licenses() {
    mkdir -p "$1"
    install -m 644 LICENSE "$1/CapTerm-Apache-2.0.txt"
    install -m 644 assets/fonts/*-OFL.txt assets/licenses/*.txt "$1/"
}

# On macOS runners diskimages-helper can briefly hold the new image open.
# Retry only contention, never a corrupt image or a failed checksum.
retry_hdiutil() {
    local delay output status
    for delay in 2 5 10; do
        if output=$(hdiutil "$@" 2>&1); then
            printf '%s\n' "$output"
            return 0
        else
            status=$?
        fi
        printf '%s\n' "$output" >&2
        case "$output" in
            *"Resource busy"*|*"Resource temporarily unavailable"*)
                echo "Retrying hdiutil $1 in ${delay}s" >&2
                sleep "$delay" ;;
            *) return "$status" ;;
        esac
    done
    hdiutil "$@"
}

case "$platform" in
    macos)
        [[ "$(lipo -archs "$binary")" == "$arch" ]]
        app="$work/image/CapTerm.app"
        mkdir -p "$app/Contents/"{MacOS,Resources}
        install -m 755 "$binary" "$app/Contents/MacOS/capterm"
        copy_licenses "$app/Contents/Resources/licenses"

        iconset="$work/CapTerm.iconset"
        mkdir "$iconset"
        for size in 16 32 128 256 512; do
            sips -z "$size" "$size" design/icon/capterm.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
            sips -z "$((size * 2))" "$((size * 2))" design/icon/capterm.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
        done
        iconutil -c icns "$iconset" -o "$app/Contents/Resources/CapTerm.icns"

        cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDisplayName</key><string>CapTerm</string>
    <key>CFBundleName</key><string>CapTerm</string>
    <key>CFBundleExecutable</key><string>capterm</string>
    <key>CFBundleIdentifier</key><string>io.github.yulianjie.capterm</string>
    <key>CFBundleIconFile</key><string>CapTerm.icns</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF
        plutil -lint "$app/Contents/Info.plist"
        codesign --force --sign - "$app"
        ln -s /Applications "$work/image/Applications"
        dmg="$dist/CapTerm-$version-macos-$arch.dmg"
        # Leave room for filesystem metadata beyond hdiutil's source-folder estimate.
        image_kib=$(du -sk "$work/image" | cut -f1)
        image_mib=$(( (image_kib + 1023) / 1024 + 64 ))
        retry_hdiutil create -size "${image_mib}m" -volname CapTerm \
            -srcfolder "$work/image" -format UDZO -ov "$dmg"
        retry_hdiutil verify "$dmg"
        mkdir "$mount"
        hdiutil attach "$dmg" -nobrowse -readonly -mountpoint "$mount"
        mounted=true
        codesign --verify --deep --strict --verbose "$mount/CapTerm.app"
        cmp "$app/Contents/MacOS/capterm" "$mount/CapTerm.app/Contents/MacOS/capterm"
        ;;
    linux)
        test "$(dpkg --print-architecture)" = "$arch"
        stage="$work/debian/capterm"
        install -Dm755 "$binary" "$stage/usr/bin/capterm"
        install -Dm644 design/icon/capterm.svg "$stage/usr/share/icons/hicolor/scalable/apps/capterm.svg"
        copy_licenses "$stage/usr/share/doc/capterm"
        mv "$stage/usr/share/doc/capterm/CapTerm-Apache-2.0.txt" "$stage/usr/share/doc/capterm/copyright"

        mkdir -p "$stage/usr/share/applications"
        cat > "$stage/usr/share/applications/capterm.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=CapTerm
Comment=SSH workbench
Exec=capterm
Icon=capterm
Terminal=false
Categories=System;TerminalEmulator;
EOF

        mkdir -p "$work/debian" "$stage/DEBIAN"
        cat > "$work/debian/control" <<EOF
Source: capterm

Package: capterm
Architecture: any
EOF
        depends=$(cd "$work" && dpkg-shlibdeps -O -edebian/capterm/usr/bin/capterm)
        cat > "$stage/DEBIAN/control" <<EOF
Package: capterm
Version: $version
Architecture: $arch
Section: utils
Priority: optional
Maintainer: CapTerm maintainers <34149758+yulianjie@users.noreply.github.com>
Depends: ${depends#shlibs:Depends=}, libvulkan1, libwayland-client0, xdg-utils
Recommends: mesa-vulkan-drivers
Homepage: https://github.com/yulianjie/capterm
Description: Native SSH workbench with SFTP and host monitoring
EOF
        deb="$dist/CapTerm-$version-linux-$arch.deb"
        dpkg-deb --root-owner-group --build "$stage" "$deb"
        sudo apt-get install -y "$deb"
        cmp "$binary" /usr/bin/capterm
        # Older tags use the short title when rebuilding their packages.
        version_pattern=${version//./[.]}
        env -u WAYLAND_DISPLAY xvfb-run -a bash -euc '
            capterm &
            pid=$!
            trap "kill $pid 2>/dev/null || true; wait $pid 2>/dev/null || true" EXIT
            timeout 30s xdotool search --sync --onlyvisible --name "$1" >/dev/null
            kill -0 "$pid"
        ' _ "^CapTerm( v${version_pattern})?$"
        ;;
    *)
        echo "Unsupported packaging platform: $platform" >&2
        exit 1
        ;;
esac
