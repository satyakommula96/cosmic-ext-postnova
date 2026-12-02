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
