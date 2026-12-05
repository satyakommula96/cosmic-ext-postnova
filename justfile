name := 'cosmic-ext-postnova'
appid := 'io.github.satyakommula96.Postnova'
rootdir := ''
prefix := '/usr'
target-dir := 'target/release'
base-dir := absolute_path(clean(rootdir / prefix))
bin-dst := base-dir / 'bin' / name
desktop-dst := base-dir / 'share' / 'applications' / appid + '.desktop'
metainfo-dst := base-dir / 'share' / 'metainfo' / appid + '.metainfo.xml'
icon-dst := base-dir / 'share' / 'icons' / 'hicolor' / 'scalable' / 'apps' / appid + '.svg'
symbolic-dst := base-dir / 'share' / 'icons' / 'hicolor' / 'symbolic' / 'apps' / appid + '-symbolic.svg'
applet := name + '-applet'
applet-dst := base-dir / 'bin' / applet
applet-desktop-dst := base-dir / 'share' / 'applications' / appid + '.Applet.desktop'

default: build-release

build-debug *args:
    cargo build {{args}}

build-release *args:
    cargo build --release -p {{name}} -p {{applet}} {{args}}

run *args:
    env RUST_BACKTRACE=full cargo run --release {{args}}

check:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

# Which cached emails render differently than at BASE (default main), with
# before/after PNGs in target/render-diff/png
render-diff base='main':
    scripts/render-diff.sh {{base}}

# Stricter lints, as in the COSMIC templates (warnings only)
check-pedantic:
    cargo clippy --workspace --all-targets -- -W clippy::pedantic

# Vendors dependencies for offline (distribution) builds: vendor.tar
vendor:
    mkdir -p .cargo
    cargo vendor --sync crates/applet/Cargo.toml --sync crates/mail-core/Cargo.toml --sync crates/mail-render/Cargo.toml | head -n -1 > .cargo/config.toml
    echo 'directory = "vendor"' >> .cargo/config.toml
    tar pcf vendor.tar vendor .cargo/config.toml
    rm -rf vendor .cargo

# Extracts vendor.tar
vendor-extract:
    rm -rf vendor .cargo
    tar pxf vendor.tar

# Builds release binaries from vendored sources, without the network
build-vendored *args: vendor-extract
    cargo build --release --frozen --offline -p {{name}} -p {{applet}} {{args}}

# Removes vendored sources
clean-vendor:
    rm -rf .cargo vendor vendor.tar

# Sets the version, commits and makes an annotated tag (push it to release)
tag version:
    sed -i '0,/^version = ".*"/s//version = "{{version}}"/' Cargo.toml
    cargo update --workspace --offline
    git commit -am "Release {{version}}"
    git tag -a "v{{version}}" -m "Postnova {{version}}"
    @echo 'Now: git push && git push origin v{{version}}'

# AppImage (portable, for most distributions): target/appimage/*.AppImage.
# Needs appimagetool (APPIMAGETOOL=path/to/appimagetool-x86_64.AppImage).
appimage:
    cargo build --profile dist --locked -p {{name}}
    rm -rf target/AppDir
    install -Dm0755 target/dist/{{name}} target/AppDir/usr/bin/{{name}}
    install -Dm0644 target/xdgen/app.desktop target/AppDir/{{appid}}.desktop
    install -Dm0644 target/xdgen/app.desktop target/AppDir/usr/share/applications/{{appid}}.desktop
    install -Dm0644 target/xdgen/app.metainfo.xml target/AppDir/usr/share/metainfo/{{appid}}.appdata.xml
    install -Dm0644 resources/icons/hicolor/scalable/apps/{{appid}}.svg target/AppDir/{{appid}}.svg
    install -Dm0644 resources/icons/hicolor/scalable/apps/{{appid}}.svg target/AppDir/usr/share/icons/hicolor/scalable/apps/{{appid}}.svg
    ln -sf usr/bin/{{name}} target/AppDir/AppRun
    mkdir -p target/appimage
    ARCH=x86_64 "${APPIMAGETOOL:-appimagetool}" --appimage-extract-and-run --no-appstream target/AppDir "target/appimage/Postnova-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)-x86_64.AppImage"

# Test coverage (needs cargo-llvm-cov): summary here, HTML report opened
coverage:
    cargo llvm-cov --workspace --html --open

install:
    install -Dm0755 {{target-dir}}/{{name}} {{bin-dst}}
    install -Dm0644 target/xdgen/app.desktop {{desktop-dst}}
    install -Dm0644 target/xdgen/app.metainfo.xml {{metainfo-dst}}
    install -Dm0644 resources/icons/hicolor/scalable/apps/{{appid}}.svg {{icon-dst}}
    install -Dm0644 resources/icons/hicolor/symbolic/apps/{{appid}}-symbolic.svg {{symbolic-dst}}
    install -Dm0755 {{target-dir}}/{{applet}} {{applet-dst}}
    install -Dm0644 target/xdgen/applet.desktop {{applet-desktop-dst}}

uninstall:
    rm -f {{bin-dst}} {{desktop-dst}} {{metainfo-dst}} {{icon-dst}} {{symbolic-dst}} {{applet-dst}} {{applet-desktop-dst}}

# Quits the running app, puts the new app and applet binaries in place of
# the installed ones (sudo) and starts them again. Installing a .deb later
# puts the packaged binaries back.
# Build a release and swap it in for the installed Postnova (for testing)
dev-install: build-release
    #!/usr/bin/env bash
    set -euo pipefail
    # Matched on the command line: process names are cut to 15 letters,
    # the same for the app and the applet.
    app='^(/usr/bin/)?{{name}}( |$)'
    applet='^(/usr/bin/)?{{applet}}( |$)'
    # Root first, so a refused password leaves the app running. sudo needs
    # a terminal to ask; without one (e.g. Claude Code's `!`) the desktop
    # asks instead, through pkexec, when the binaries are copied.
    if [ -t 0 ]; then
        sudo -v
        as_root=(sudo)
    else
        command -v pkexec >/dev/null \
            || { echo "No terminal to ask for the password: run this in a terminal."; exit 1; }
        as_root=(pkexec)
    fi
    if pgrep -f "$app" >/dev/null; then
        echo "Quitting Postnova…"
        {{bin-dst}} --quit || true
        # It may finish sending queued mail first; then it is stopped.
        for _ in $(seq 20); do pgrep -f "$app" >/dev/null || break; sleep 0.5; done
        if pgrep -f "$app" >/dev/null; then
            echo "Still running after 10 s: stopping it."
            pkill -f "$app" || true
        fi
    fi
    # One command, so pkexec asks once. If it is refused, start the
    # installed app again before giving up.
    if ! "${as_root[@]}" sh -c 'install -s -m 0755 "$1" "$2" && install -s -m 0755 "$3" "$4"' sh \
        "$PWD/{{target-dir}}/{{name}}" {{bin-dst}} "$PWD/{{target-dir}}/{{applet}}" {{applet-dst}}; then
        echo "Not installed; starting the installed Postnova again."
        setsid {{bin-dst}} --background >/dev/null 2>&1 < /dev/null &
        exit 1
    fi
    # The panel starts its applets again when one exits.
    pkill -f "$applet" || true
    setsid {{bin-dst}} --background >/dev/null 2>&1 < /dev/null &
    sleep 3
    pgrep -f "$applet" >/dev/null \
        || echo "The panel did not restart the applet: log out and in, or re-add it in Panel settings."
    echo "Installed {{bin-dst}} and {{applet-dst}}; Postnova is running in the background."

# Debian package for Pop!_OS / Ubuntu: target/debian/*.deb
deb:
    packaging/deb.sh
