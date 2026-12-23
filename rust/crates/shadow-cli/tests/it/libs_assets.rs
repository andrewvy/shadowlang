//! The blessed library shadowlang/assets (rust/test-libs/assets.shd): its own tests pass, it publishes, and an
//! app that pins it makes thumbnails and a CSS bundle by recipe and links them in a page.

use std::path::Path;
use std::process::Command;

fn shadow(cwd: &Path, registry: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .current_dir(cwd)
        .env("SHADOW_HOME", cwd.join(".shadow"))
        .env("SHADOW_REGISTRY", registry)
        .env("NO_COLOR", "1")
        .env_remove("SHADOW_STORE")
        .env_remove("SHADOW_STD_SOURCE")
        .args(args)
        .output()
        .unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn ok(cwd: &Path, registry: &Path, args: &[&str]) -> String {
    let (good, out) = shadow(cwd, registry, args);
    assert!(good, "shadow {}: {out}", args.join(" "));
    out
}

const APP: &str = r#"
asset photo = "ui/photo.png"
asset site = "ui/site.css"
asset more = "ui/more.css"

fn home(): Html {
  <main>
    {assets.stylesheet(assets.bundle([site, more]))}
    {assets.picture(photo, assets.PictureOptions { widths: [16, 32, 128], formats: [Avif, Jpeg], alt: "a photo", sizes: "" })}
    <img src={assets.cover(photo, 24, 24)} alt="thumb" />
  </main>
}

fn made(): Text / {Derive} {
  let t = Derive.get(assets.cover(photo, 24, 24));
  let c = Derive.get(assets.bundle([site, more]));
  Asset.mediaType(t) ++ " " ++ Int.toText(Option.withDefault(Asset.width(t), 0)) ++ " " ++ Asset.mediaType(c) ++ " " ++ Int.toText(Asset.size(c))
}

test recipesAreMade {
  made() == "image/avif 24 text/css 37"
}
"#;

#[test]
fn the_assets_library_tests_publishes_and_makes_an_apps_images() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, app, reg) = (dir.path().join("lib"), dir.path().join("app"), dir.path().join("registry"));
    for d in [&lib, &app, &reg, &app.join("ui")] {
        std::fs::create_dir_all(d).unwrap();
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-libs/assets.shd");
    ok(&lib, &reg, &["init"]);
    let edit = ok(&lib, &reg, &["edit", source.to_str().unwrap()]);
    assert!(!edit.contains("warning"), "{edit}");
    let tests = ok(&lib, &reg, &["test"]);
    assert!(tests.lines().filter(|l| !l.trim().is_empty()).all(|l| l.starts_with('✓')), "{tests}");
    ok(&lib, &reg, &["lib", "publish", "shadowlang/assets", "0.1.0"]);

    // A 64x48 PNG, and two stylesheets.
    let mut img = image::RgbaImage::new(64, 48);
    for (x, y, p) in img.enumerate_pixels_mut() {
        *p = image::Rgba([(x * 4) as u8, (y * 5) as u8, 128, 255]);
    }
    img.save(app.join("ui/photo.png")).unwrap();
    std::fs::write(app.join("ui/site.css"), "main { color: red }\n").unwrap();
    std::fs::write(app.join("ui/more.css"), "p { margin: 0 }\n").unwrap();
    std::fs::write(app.join("app.shd"), APP).unwrap();
    ok(&app, &reg, &["init"]);
    // The library waits on recipes, so the app allows it Derive.
    let (good, refused) = shadow(&app, &reg, &["lib", "add", "shadowlang/assets"]);
    assert!(!good && refused.contains("Derive"), "{refused}");
    ok(&app, &reg, &["lib", "add", "shadowlang/assets", "--allow", "Derive"]);
    ok(&app, &reg, &["edit", "app.shd"]);
    let tests = ok(&app, &reg, &["test", "recipesAreMade"]);
    assert!(tests.contains("✓ recipesAreMade"), "{tests}");
    let page = ok(&app, &reg, &["run", "home"]);
    assert!(
        page.contains("<link rel=\"stylesheet\" href=\"/_shadow/d/") && page.contains("<picture><source type=\"image/avif\" srcset=\"/_shadow/d/"),
        "{page}"
    );
}
