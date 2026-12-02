name := 'cosmic-mail'
appid := 'io.github.satyakommula96.CosmicMail'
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
    git tag -a "v{{version}}" -m "COSMIC Mail {{version}}"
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
    ARCH=x86_64 "${APPIMAGETOOL:-appimagetool}" --appimage-extract-and-run --no-appstream target/AppDir "target/appimage/COSMIC_Mail-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)-x86_64.AppImage"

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

# Debian package for Pop!_OS / Ubuntu: target/debian/*.deb
deb:
    packaging/deb.sh
