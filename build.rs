// SPDX-License-Identifier: GPL-3.0-only

//! Generates the desktop entries and AppStream metadata with names,
//! comments and keywords translated from the Fluent files (as the COSMIC
//! app template does), into `target/xdgen/`.

use std::{env, fs, path::Path};
use xdgen::{App, Context, FluentString};

fn main() {
    println!("cargo::rerun-if-changed=i18n");
    println!("cargo::rerun-if-changed=resources");
    let ctx = Context::new("i18n", env::var("CARGO_PKG_NAME").unwrap()).unwrap();
    let app = App::new(FluentString("app-title"))
        .comment(FluentString("app-comment"))
        .keywords(FluentString("app-keywords"));
    let applet = App::new(FluentString("app-title"))
        .comment(FluentString("applet-comment"))
        .keywords(FluentString("applet-keywords"));

    let output = Path::new("target/xdgen");
    fs::create_dir_all(output).unwrap();
    let write = |name: &str, text: String| fs::write(output.join(name), text).unwrap();
    write(
        "app.desktop",
        app.expand_desktop("resources/app.desktop", &ctx).unwrap(),
    );
    write(
        "app.metainfo.xml",
        app.expand_metainfo("resources/app.metainfo.xml", &ctx)
            .unwrap(),
    );
    write(
        "applet.desktop",
        applet
            .expand_desktop("resources/applet.desktop", &ctx)
            .unwrap(),
    );
}
