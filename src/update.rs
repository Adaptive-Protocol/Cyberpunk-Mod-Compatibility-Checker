//! Updates: takes in a newer compat.toml or net.toml the player chose. Besides remove.rs, the only code that writes a
//! file, and only ever `compat.toml` or `net.toml` in the app's list folder. Nothing is fetched: the player brings the file.
use crate::{check::{Manifest, name, read}, net::List};
use std::{fs, io::Write, path::{Path, PathBuf}};

/// Where a newer list lives: next to the app, or on a Mac in its settings folder (a file added inside the .app would
/// break its signature).
pub fn dir() -> Option<PathBuf> {
    if cfg!(target_os = "macos") { eframe::storage_dir(crate::TITLE) } else { std::env::current_exe().ok()?.parent().map(Path::to_path_buf) }
}

/// Checks the list in `src` and, if it's valid and newer than the one in use (`compat` and `net` are their `updated`
/// dates), puts it in `dir` in place of the old file. Says what happened; on Err nothing was changed.
pub fn install(src: &Path, dir: &Path, compat: &str, net: &str) -> Result<String, String> {
    const CAP: u64 = 4 << 20;
    let b = read(src, CAP + 1).ok_or_else(|| format!("{} couldn't be read. Nothing was changed.", src.display()))?;
    if b.len() as u64 > CAP { return Err(format!("{} is too large to be a list. Nothing was changed.", name(src))) }
    let t = String::from_utf8_lossy(&b);
    let (c, n) = (Manifest::parse(&t).map(|m| m.updated), List::parse(&t).map(|l| l.updated));
    let mut kinds = [("compat.toml", "compatibility list", c, compat), ("net.toml", "Framework Net list", n, net)];
    if name(src).to_ascii_lowercase().starts_with("net") { kinds.swap(0, 1) }      // a list with no entries reads as either
    let Some((file, what, Ok(new), cur)) = kinds.iter().find(|k| k.2.is_ok()) else {
        return Err(format!("{} isn't a list this version can read ({}). Nothing was changed.", name(src), kinds[0].2.as_ref().err().map_or("", String::as_str)))
    };
    // dates compare as text, so only a full YYYY-MM-DD may be kept: "2026-12-9" would outrank every later list
    if new.len() != 10 || !new.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() }) {
        return Err(format!("{} is dated {new:?}, which isn't a date like 2026-12-14. Nothing was changed.", name(src)))
    }
    if new.as_str() <= *cur {
        return Err(format!("{} is a {what} dated {new}, and the one in use is {}. Nothing was changed.", name(src), if new.as_str() == *cur { "the same".to_string() } else { format!("newer ({cur})") }))
    }
    let (to, tmp) = (dir.join(file), dir.join(format!("{file}.new")));
    if fs::symlink_metadata(&to).is_ok_and(|m| !m.is_file()) { return Err(format!("{} isn't a plain file, so it was left alone. Nothing was changed.", to.display())) }
    let _ = fs::remove_file(&tmp);          // a leftover, or a link put there: never written through
    let write = || fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| { f.write_all(&b)?; f.sync_all() });
    fs::create_dir_all(dir).and_then(|()| write()).and_then(|()| fs::rename(&tmp, &to)).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Couldn't write to {} ({e}). Move the app to a folder you own, such as Documents, and try again. Nothing was changed.", dir.display())
    })?;
    Ok(format!("The {what} is now {new} (it was {cur}). It's kept as {} and used from now on.", to.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_a_valid_newer_list() {
        let d = std::env::temp_dir().join(format!("ccc-update-{}", std::process::id()));
        let (from, app) = (d.join("downloads"), d.join("app"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&app).unwrap();
        let put = |n: &str, t: &str| { fs::write(from.join(n), t).unwrap(); from.join(n) };
        let go = |p: &Path| install(p, &app, "2026-12-14", "2026-11-25");
        let list = |date: &str| format!("schema = 1\nupdated = \"{date}\"\nbuild = [{{ game = \"2.6\" }}]\n");
        // newer: it replaces the old file, whatever it was called
        fs::write(app.join("compat.toml"), "old").unwrap();
        assert!(go(&put("compat (1).toml", &list("2026-12-20"))).unwrap().starts_with("The compatibility list is now 2026-12-20 (it was 2026-12-14)."));
        assert_eq!(fs::read_to_string(app.join("compat.toml")).unwrap(), list("2026-12-20"));
        assert!(go(&put("net.toml", "schema = 1\nupdated = \"2026-12-01\"\n")).unwrap().starts_with("The Framework Net list is now 2026-12-01"));
        assert!(go(&put("n.toml", "schema = 1\nupdated = \"2026-12-02\"\n[[reach]]\ndetect = \"r6/scripts/X\"\nreach = \"contained\"\nwhy = \"w\"\n")).unwrap().contains("Framework Net list"));
        // the same date, an older one, an unknown field, schema 2, not a list at all: refused, and nothing is written
        let before = fs::read(app.join("compat.toml")).unwrap();
        for (t, why) in [(list("2026-12-14"), "the one in use is the same"), (list("2026-01-01"), "the one in use is newer (2026-12-14)"),
                         (list("2026-12-30") + "max = 1\n", "isn't a list this version can read (unknown field `max`"),
                         (list("2026-12-30").replace("schema = 1", "schema = 2"), "unsupported schema 2"), ("hello".into(), "isn't a list this version can read")] {
            let e = go(&put("compat.toml", &t)).unwrap_err();
            assert!(e.contains(why) && e.ends_with("Nothing was changed."), "{e}");
        }
        assert_eq!(fs::read(app.join("compat.toml")).unwrap(), before);
        // a badly written date would outrank later lists; a net list under another name is refused in its own words
        assert!(go(&put("compat.toml", &list("2026-12-9"))).unwrap_err().contains("isn't a date like"));
        assert!(go(&put("net (1).toml", "schema = 1\nupdated = \"2026-12-30\"\n[[core]]\nname = \"X\"\n")).unwrap_err().contains("missing field"));
        assert_eq!(fs::read(app.join("compat.toml")).unwrap(), before);
        // a link left at the temp path is removed, never written through
        #[cfg(unix)] {
            fs::write(d.join("target"), "untouched").unwrap();
            std::os::unix::fs::symlink(d.join("target"), app.join("compat.toml.new")).unwrap();
            go(&put("compat.toml", &list("2026-12-21"))).unwrap();
            assert_eq!(fs::read_to_string(d.join("target")).unwrap(), "untouched");
            assert!(fs::symlink_metadata(app.join("compat.toml")).unwrap().is_file());
        }
        // a folder that can't be written (here: a file where the folder should be) is named
        assert!(install(&put("compat.toml", &list("2026-12-30")), &from.join("n.toml"), "2026-12-14", "").unwrap_err().starts_with("Couldn't write to "));
        assert!(fs::read_dir(&app).unwrap().count() == 2);          // no .new file left behind
        fs::remove_dir_all(&d).unwrap();
    }
}
