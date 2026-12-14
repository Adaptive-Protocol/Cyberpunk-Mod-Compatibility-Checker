//! The **Framework Net** (CONTEXT.md): what each mod needs and changes, read from its own files, and what that means
//! together. Read-only, like check.rs. A row is red only for a certain break; an **Overlap** is a neutral note.
use crate::check::{Hook, Reds, Script, cmp_ver, count, ext, files, key, list, name, read, resolve, walk, wild};
use serde::Deserialize;
use std::{collections::{BTreeMap, BTreeSet}, fs, io::{self, Read, Seek, SeekFrom}, path::{Path, PathBuf}, sync::LazyLock};

pub const BUILT_IN: &str = include_str!("../net.toml");
static BUILT: LazyLock<List> = LazyLock::new(|| List::parse(BUILT_IN).expect("built-in net.toml is valid"));

/// The Net's own list (net.toml), separate from compat.toml so that v1.x apps, which reject anything new there, keep
/// working (docs/adr/0001-net-list-file.md). It names the **Suite cores** the app can't recognise from scripts alone.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct List {
    pub schema: u32,
    pub updated: String,
    #[serde(default)] pub core: Vec<Core>,
    #[serde(default)] pub reach: Vec<Fix>,
}

/// An archive **Suite core**: how to find it, what it needs, its versions by fingerprint, and its **Suite mods**.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Core {
    pub name: String,
    #[serde(default)] pub nexus_id: Option<u32>,
    pub detect: Vec<String>,
    #[serde(default)] pub needs: Vec<String>,           // framework names, as in compat.toml
    #[serde(default)] pub reach: Option<Reach>,
    #[serde(default)] pub versions: Vec<Version>,
    #[serde(default)] pub suite: Vec<Suite>,
    pub source: String,
    pub date: String,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Version { pub version: String, pub fingerprint: String }

/// Mods that need the core: a path glob, and the lowest core version they work with, when known.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Suite { pub detect: String, #[serde(default)] pub min: Option<String> }

/// A correction to how far a mod reaches, where its files mislead.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Fix { pub detect: String, pub reach: Reach, pub why: String }

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Reach { Contained, Engine }

impl List {
    #[cfg(test)]
    pub const EMPTY: Self = Self { schema: 1, updated: String::new(), core: Vec::new(), reach: Vec::new() };

    pub fn parse(text: &str) -> Result<Self, String> {
        let l: Self = toml::from_str(text).map_err(|e| e.message().to_string())?;
        if l.schema != 1 { return Err(format!("unsupported schema {}", l.schema)) }
        let safe = |p: &str| crate::check::inside(p);
        for c in &l.core {
            if c.detect.is_empty() || c.nexus_id == Some(0) { return Err(format!("{}: a core needs a detect path and a real nexus_id", c.name)) }
            if let Some(p) = c.detect.iter().chain(c.suite.iter().map(|s| &s.detect)).find(|p| !safe(p)) { return Err(format!("{}: path {p:?} must stay inside the game folder", c.name)) }
            if let Some(v) = c.versions.iter().find(|v| u64::from_str_radix(&v.fingerprint, 16).is_err()) { return Err(format!("{}: fingerprint {:?} isn't hex", c.name, v.fingerprint)) }
        }
        if let Some(f) = l.reach.iter().find(|f| !safe(&f.detect)) { return Err(format!("reach: path {:?} must stay inside the game folder", f.detect)) }
        Ok(l)
    }

    /// The built-in list, or a valid net.toml in `dir` with a later `updated` date, with a warning when one was ignored.
    pub fn load(dir: Option<&Path>) -> (Self, &'static str, Option<String>) {
        let Some(p) = dir.map(|d| d.join("net.toml")).filter(|p| p.is_file()) else { return (BUILT.clone(), "built in", None) };
        match read(&p, 4 << 20).ok_or_else(|| "unreadable".to_string()).and_then(|b| Self::parse(&String::from_utf8_lossy(&b))) {
            Ok(l) if l.updated > BUILT.updated => (l, if cfg!(target_os = "macos") { "from the net.toml in the app's settings folder" } else { "from the net.toml next to the app" }, None),
            Ok(_) => (BUILT.clone(), "built in", Some(format!("{} is older than the built-in Net list, so it was ignored.", p.display()))),
            Err(e) => (BUILT.clone(), "built in", Some(format!("{} couldn't be read ({e}), so the built-in Net list is used.", p.display()))),
        }
    }

    /// The list's correction to how far a mod with these entries reaches, and why.
    pub fn reach_of(&self, entries: &[String]) -> Option<(Reach, String)> {
        self.reach.iter().find(|f| entries.iter().any(|u| wild(&f.detect, u))).map(|f| (f.reach, f.why.clone()))
    }
}

/// FNV-1a 64, the game's own hash for paths inside archives, used here for fingerprints too.
fn fnv<'a>(b: impl IntoIterator<Item = &'a u8>) -> u64 { b.into_iter().fold(0xcbf2_9ce4_8422_2325, |h, &x| (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3)) }

/// An .archive's file index, from its own bytes: the game files it holds (path hashes) and a fingerprint of the whole
/// index, which tells one build of an archive from another. `skip` moves the reader to the index (a seek on disk, a
/// read-and-drop inside a packed Candidate), so nothing is unpacked.
pub fn index<R: Read>(r: &mut R, skip: impl FnOnce(&mut R, u64) -> io::Result<u64>) -> Option<(Vec<u64>, u64)> {
    let (mut h, mut ih) = ([0u8; 16], [0u8; 28]);
    r.read_exact(&mut h).ok()?;
    if &h[..4] != b"RDAR" { return None }
    skip(r, u64::from_le_bytes(h[8..16].try_into().ok()?).checked_sub(16)?).ok()?;
    r.read_exact(&mut ih).ok()?;
    let n = |i: usize| u64::from(u32::from_le_bytes(ih[i..i + 4].try_into().unwrap()));
    let len = n(16) * 56 + n(20) * 16 + n(24) * 8;
    if len > 512 << 20 { return None }
    let mut body = Vec::new();                  // grows as it reads: the header's length isn't trusted
    r.take(len).read_to_end(&mut body).ok()?;
    (body.len() as u64 == len).then(|| (body[..n(16) as usize * 56].chunks(56).map(|e| u64::from_le_bytes(e[..8].try_into().unwrap())).collect(), fnv(ih.iter().chain(&body))))
}

/// The index of an .archive on disk.
pub fn index_file(p: &Path) -> Option<(Vec<u64>, u64)> {
    index(&mut fs::File::open(p).ok()?, |f, n| f.seek(SeekFrom::Current(n as i64)))
}

/// A place in a mod's files: a path relative to the game folder (or as it would install, for a Candidate) and a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loc { pub file: String, pub line: usize }
impl std::fmt::Display for Loc {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, "{} line {}", self.file, self.line) }
}

/// A tweak record a mod edits (not one it creates): the field, and whether it sets it outright or only adds to or
/// removes from a list (`!append`, `!remove`), which leaves room for other mods.
#[derive(Clone, Debug)]
pub struct Rec { pub record: String, pub field: String, pub set: bool, pub at: Loc }

/// What a mod's files say about it.
#[derive(Default, Debug, Clone)]
pub struct Facts {
    pub modules: Vec<String>,                   // modules its scripts declare
    pub imports: Vec<(String, Loc)>,            // modules they need
    pub defs: Vec<(Option<String>, String)>,    // classes and functions they define, by module
    pub hooks: Vec<(Hook, String, Loc)>,        // methods they replace or wrap
    pub adds: Vec<(String, Loc)>,               // methods and fields they add to classes
    pub cet: Vec<(String, Loc)>,                // methods its CET scripts Override
    pub records: Vec<Rec>,                      // tweak records it edits
    pub archives: Vec<(String, PathBuf)>,       // its .archive files, read when needed
    pub files: BTreeMap<u64, String>,           // game files in its archives -> the archive
    pub prints: Vec<(String, u64)>,             // each archive's fingerprint
    pub uses: BTreeSet<&'static str>,           // frameworks its file types need
    pub compiled: bool,                         // a **Mods menu mod**'s compiled scripts or tweaks, which can't be read
}

impl Facts {
    /// Adds what one file says, by where it installs (`rel`, from the game folder).
    pub fn add(&mut self, rel: &str, b: &[u8]) {
        let Some(f) = needs(rel) else { return };
        self.uses.insert(f);
        let t = || String::from_utf8_lossy(b);
        match f {
            "redscript" => self.script(rel, &crate::check::reds(&t())),
            "TweakXL" if !rel.to_ascii_lowercase().ends_with(".tweak") => self.records.extend(tweaks(rel, &t())),
            "Cyber Engine Tweaks" => self.cet.extend(overrides(rel, &t())),
            _ => {}
        }
    }

    pub fn script(&mut self, file: &str, r: &Reds) {
        let at = |line| Loc { file: file.to_string(), line };
        self.modules.extend(r.module.clone());
        self.imports.extend(r.imports.iter().zip(&r.lines).map(|(m, &l)| (m.clone(), at(l))));
        self.defs.extend(r.defs.iter().map(|d| (r.module.clone(), d.clone())));
        self.hooks.extend(r.hooks.iter().map(|(h, t, l)| (*h, t.clone(), at(*l))));
        self.adds.extend(r.adds.iter().map(|(a, l)| (a.clone(), at(*l))));
    }

    /// Engine-reaching when its scripts change game code (replace or wrap a method, or Override one in CET) or it edits
    /// records it didn't create; else contained.
    pub fn reach(&self) -> Reach {
        if !self.hooks.is_empty() || !self.cet.is_empty() || !self.records.is_empty() { Reach::Engine } else { Reach::Contained }
    }

    /// Reads the archives' indexes, once.
    pub fn read_archives(&mut self) {
        for (rel, p) in std::mem::take(&mut self.archives) {
            if let Some((hs, fp)) = index_file(&p) { self.archive(&rel, &hs, fp) }
        }
    }

    /// Adds one archive's index: its fingerprint and the game files it holds.
    pub fn archive(&mut self, rel: &str, hashes: &[u64], print: u64) {
        self.prints.push((rel.to_string(), print));
        for h in hashes { self.files.entry(*h).or_insert_with(|| rel.to_string()); }
    }
}

/// The framework a file needs, by its type and place: redscript for scripts, ArchiveXL for .xl files, TweakXL for
/// tweaks, Cyber Engine Tweaks for CET mods' Lua, RED4ext for its plugins.
pub fn needs(rel: &str) -> Option<&'static str> {
    let low = rel.to_ascii_lowercase();
    Some(if low.ends_with(".reds") { "redscript" } else if low.ends_with(".xl") { "ArchiveXL" }
        else if low.starts_with("r6/tweaks/") && [".yaml", ".yml", ".tweak"].iter().any(|e| low.ends_with(e)) { "TweakXL" }
        else if low.starts_with("bin/x64/plugins/cyber_engine_tweaks/mods/") && low.ends_with(".lua") { "Cyber Engine Tweaks" }
        else if low.starts_with("red4ext/plugins/") && low.ends_with(".dll") { "RED4ext" } else { return None })
}

/// The records a TweakXL .yaml edits, by field: top-level keys are records, the keys under them fields. A record with
/// `$type` or `$base` is the mod's own and left out. A flat key ("Record.field: value") sets that one field.
fn tweaks(file: &str, t: &str) -> Vec<Rec> {
    let merge = |l: &str| ["!append", "!remove", "!prepend"].iter().any(|t| l.contains(t));
    // YAML anchors (`&Poses`) whose items merge, so that a field set to `*Poses` merges too
    let lines: Vec<&str> = t.lines().collect();
    let anchors: Vec<&str> = lines.iter().enumerate().filter_map(|(i, l)| {
        let a = l.split('&').nth(1)?.split_whitespace().next()?;
        let d = l.len() - l.trim_start().len();
        lines[i + 1..].iter().take_while(|n| n.trim().is_empty() || n.len() - n.trim_start().len() > d || n.trim_start().starts_with('-')).any(|n| merge(n)).then_some(a)
    }).collect();
    let set = |v: &str| !v.starts_with('!') && !v.strip_prefix(['*', '&']).is_some_and(|a| anchors.contains(&a.split_whitespace().next().unwrap_or("")));
    let (mut out, mut recs, mut cur, mut own, mut indent): (Vec<Rec>, Vec<Rec>, Option<String>, bool, Option<usize>) = (vec![], vec![], None, false, None);
    for (n, raw) in t.trim_start_matches('\u{feff}').lines().enumerate() {
        let l = raw.split(" #").next().unwrap_or("").trim_end();
        if l.trim().is_empty() || l.trim_start().starts_with('#') { continue }
        let depth = l.len() - l.trim_start().len();
        let (k, v) = l.trim().split_once(':').map_or((l.trim(), ""), |(k, v)| (k.trim().trim_matches(['"', '\'']), v.trim()));
        let at = Loc { file: file.to_string(), line: n + 1 };
        if depth == 0 {
            if !own { out.append(&mut recs) }
            (recs, cur, own, indent) = (vec![], None, false, None);
            if v.is_empty() { cur = Some(k.to_string()) }
            else if let Some((r, f)) = k.rsplit_once('.') && !k.starts_with('-') { out.push(Rec { record: r.into(), field: f.into(), set: set(v), at }) }
        } else if let Some(r) = &cur {
            let ind = *indent.get_or_insert(depth);
            // a field with nothing after the colon holds a list or map below: set outright unless an item merges
            if depth == ind && !k.starts_with('-') {
                own |= ["$type", "$base", "$instances"].contains(&k);
                recs.push(Rec { record: r.clone(), field: k.to_string(), set: set(v), at });
            } else if (depth > ind || k.starts_with('-')) && merge(l) && let Some(f) = recs.last_mut() { f.set = false }
        }
    }
    if !own { out.extend(recs) }
    out
}

/// The methods a CET mod's Lua Overrides without calling the original: `Override("Class", "Method", function(self, wrapped)
/// ... end)` where `wrapped(` never follows. One that calls it chains like a redscript wrap, so it's left out.
fn overrides(file: &str, t: &str) -> Vec<(String, Loc)> {
    let lines: Vec<&str> = t.lines().collect();
    lines.iter().enumerate().filter_map(|(n, l)| {
        let r = l.split("Override(").nth(1)?;
        let q: Vec<&str> = r.split(['"', '\'']).collect();
        if q.len() < 5 || !q[0].trim().is_empty() || q[2].trim() != "," || q[1].contains(' ') || q[3].contains(' ') { return None }
        let params = q[4].split("function").nth(1).and_then(|f| f.split('(').nth(1)).and_then(|f| f.split(')').next()).unwrap_or("");
        let last = params.rsplit(',').next().unwrap_or("").trim();
        let call = format!("{last}(");
        let calls = !last.is_empty() && last != "self" && lines[n..].iter().take(400).any(|x| x.replace(' ', "").contains(&call) && !x.contains("function"));
        (!calls).then(|| (format!("{}.{}", q[1], q[3]), Loc { file: file.into(), line: n + 1 }))
    }).collect()
}

/// "DigitalVixenCore.Api4_9_14" -> ("DigitalVixenCore", "4.9.14"): a version-marker module, which a **Suite mod**
/// imports to require that version of its core (DigitalVixen's convention).
pub fn marker(m: &str) -> Option<(&str, String)> {
    let (parent, last) = m.rsplit_once('.')?;
    let nums = last.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    let parts: Vec<&str> = nums.split('_').collect();
    (parts.len() >= 2 && nums.len() < last.len() && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))).then(|| (parent, parts.join(".")))
}

/// Why modules a script imports are missing, in words: "needs DigitalVixenCore 4.9.14 or newer (the installed copy goes
/// up to 4.9.12)" for a version marker, else "builds on X, which no installed mod provides".
pub fn missing(mods: &[String], declared: &[&str]) -> String {
    let (mut old, mut none) = (vec![], vec![]);
    for m in mods {
        match marker(m) {
            Some((p, v)) => {
                let have = declared.iter().filter_map(|d| marker(d).filter(|(dp, _)| *dp == p).map(|x| x.1)).max_by(|a, b| cmp_ver(a, b));
                old.push(match have { Some(h) => format!("{p} {v} or newer (the installed copy goes up to {h})"), None => format!("{p} {v} or newer, which isn't installed") });
            }
            None => none.push(m.clone()),
        }
    }
    let mut s = vec![];
    if !old.is_empty() { s.push(format!("It needs {}: update or install it, or remove this one too.", list(&old))) }
    if !none.is_empty() { s.push(format!("It builds on {}, which no installed mod provides: install or put back the mod that does, or remove this one too.", list(&none))) }
    s.join(" ")
}

/// One mod as the Net sees it: its name, where it is (root, as in check.rs), its **Mod entries** and its facts.
#[derive(Debug, Default, Clone)]
pub struct Mod { pub name: String, pub root: usize, pub entries: Vec<String>, pub facts: Facts, pub reach: Option<(Reach, String)>, pub version: Option<String>, pub menu: bool }   // reach: the list's correction and why; version: MO2's; menu: a **Mods menu mod**

/// A row in the Net's group: a title, the lines under it, and the mods it's about (by index).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row { pub title: String, pub lines: Vec<String>, pub mods: Vec<usize> }

/// A certain break the Net found, for a red row: the mod (by index), the entry to offer, the mod's name, and why.
#[derive(Debug, Clone)]
pub struct Break { pub at: usize, pub entry: String, pub name: String, pub why: String }

/// What a scan learned about the installed mods, kept for the **Pre-install check**: the mods and their facts, the
/// modules frameworks declare, the frameworks installed and each one's paths, and the game's own files and the mods with
/// every archive's index read (both once, on the first check).
#[derive(Debug, Default)]
pub struct Installed {
    pub mods: Vec<Mod>, pub fw: BTreeSet<String>, pub has: BTreeSet<String>, pub frameworks: Vec<(String, Vec<String>)>,
    pub mac: bool, pub game: PathBuf, pub game_files: std::sync::OnceLock<BTreeSet<u64>>, pub read: std::sync::OnceLock<Vec<Mod>>,
    pub clashes: Vec<crate::check::Pattern>,    // the list's file-reading patterns for this game build
    pub build: Option<String>,                  // the game's product version, as the report shows it
}

/// The Net: its rows, its certain breaks, how many mods are engine-reaching and how many are **Mods menu mods**, and a
/// notice naming those whose compiled scripts or tweaks can't be checked against the script and tweak mods.
#[derive(Debug, Default)]
pub struct Net { pub cores: Vec<Row>, pub overlaps: Vec<Row>, pub details: Vec<Row>, pub breaks: Vec<Break>, pub engine: usize, pub menu: usize, pub notice: Option<String> }

/// Groups the install's mod entries into mods: one per Mod Organizer 2 mod, else by the owner Vortex records, else by
/// name (X.archive, X.xl and r6/scripts/X are one mod). `skip` leaves out frameworks.
pub fn mods(roots: &[&Path], entries: &[Vec<String>], scripts: &[Script], owner: &dyn Fn(&str) -> Option<String>, skip: &dyn Fn(&str) -> bool, nl: &List) -> Vec<Mod> {
    let (g, mut seen) = (roots.len() - 1, std::collections::HashSet::new());
    let mut by: BTreeMap<(usize, String), Mod> = BTreeMap::new();
    for (r, l) in entries.iter().enumerate() {
        for u in l.iter().filter(|u| !skip(u)) {
            let (k, name) = if r != g { (String::new(), crate::check::name(roots[r])) } else if let Some(o) = owner(u) { (o.to_lowercase(), o) } else {
                let n = u.rsplit('/').next().unwrap_or(u);
                (key(u), n.split('.').next().filter(|s| !s.is_empty()).unwrap_or(n).to_string())
            };
            let m = by.entry((r, k)).or_insert_with(|| Mod { name, root: r, ..Default::default() });
            m.entries.push(u.clone());
            let p = roots[r].join(u);
            let mut add = |f: PathBuf| {
                let Ok(rel) = f.strip_prefix(roots[r]).map(|x| x.to_string_lossy().replace('\\', "/")) else { return };
                if !seen.insert(rel.to_lowercase()) { return }          // the first root (highest MO2 priority) wins
                if ext(&f, &["archive"]) { m.facts.archives.push((rel, f)) }
                else if ext(&f, &["yaml", "yml", "lua"]) { if let Some(b) = read(&f, 8 << 20) { m.facts.add(&rel, &b) } }
                else if ext(&f, &["dll", "xl", "tweak"]) { m.facts.add(&rel, &[]) }  // only their type counts
            };
            if p.is_dir() { walk(&p, 0, &mut add) } else { add(p) }
        }
    }
    for s in scripts.iter().filter(|s| !skip(&s.unit)) {
        if let Some(m) = by.values_mut().find(|m| m.root == s.root && m.entries.contains(&s.unit)) { m.facts.script(&s.file, s); m.facts.uses.insert("redscript"); }
    }
    let mut v: Vec<Mod> = by.into_values().collect();
    for m in &mut v { m.reach = nl.reach_of(&m.entries) }
    v
}

/// The **Mods menu mods**: each folder the game's built-in Mods menu downloaded a mod into, mod.io/<id>/mods/<mod id>
/// under `public` (see locate::public), and each creator's test copy of that layout in the game folder's r6/c77. One
/// holds a folder of .archive files (an .archive.xl there is JSON), compiled scripts (scripts/*.redscripts) or tweaks
/// (tweaks/*.json). Only the archives' indexes are read, for **Overlaps**: compiled scripts and tweaks can't be, and
/// neither is whether the menu enabled the mod. Its real name isn't read either, so it goes by the folder its archives
/// are in (else an archive's, script's or tweak's own name) and its mod folder. It has no **Mod entries**, so nothing
/// ever offers it for removal. Links and junctions aren't followed.
pub fn menu(public: Option<&Path>, game: &Path) -> Vec<Mod> {
    let plain = |root: &Path, path: &[&str]| path.iter().fold(vec![root.to_path_buf()], |v, part| v.iter().flat_map(|d| fs::read_dir(d).into_iter().flatten().flatten())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && (*part == "*" || e.file_name().eq_ignore_ascii_case(part))).map(|e| e.path()).collect());   // `*`: any folder
    let found = public.into_iter().flat_map(|p| plain(p, &["mod.io", "*", "mods", "*"])).map(|d| (d, "Mods menu ")).chain(plain(game, &["r6", "c77", "*"]).into_iter().map(|d| (d, "r6/c77/")));
    let mut v: Vec<Mod> = found.filter_map(|(d, at)| {
        let (mut m, mut names) = (Mod { root: usize::MAX, menu: true, ..Default::default() }, vec![]);    // names: (not an archive's, name)
        let stem = |f: &Path| f.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        walk(&d, 0, &mut |f: PathBuf| {
            if ext(&f, &["archive"]) {
                let Ok(rel) = f.strip_prefix(&d).map(|x| x.to_string_lossy().replace('\\', "/")) else { return };
                names.push((false, rel.split_once('/').map_or_else(|| stem(&f), |x| x.0.to_string())));
                m.facts.archives.push((rel, f));
            } else if ext(&f, &["redscripts"]) || ext(&f, &["json"]) && f.parent().is_some_and(|p| name(p).eq_ignore_ascii_case("tweaks")) { names.push((true, stem(&f))); m.facts.compiled = true }
        });
        m.name = format!("{} ({at}{})", names.into_iter().min_by_key(|(code, n)| (*code, n.to_lowercase()))?.1, name(&d));
        Some(m)
    }).collect();
    v.sort_by_key(|m| m.name.to_lowercase());
    v
}

impl Mod {
    pub fn reach(&self) -> Reach { self.reach.as_ref().map_or_else(|| self.facts.reach(), |r| r.0) }
}

/// A core's version, from its archives' fingerprints.
fn version<'a>(c: &'a Core, m: &Mod) -> Option<&'a str> {
    m.facts.prints.iter().find_map(|(_, fp)| c.versions.iter().find(|v| u64::from_str_radix(&v.fingerprint, 16).ok() == Some(*fp)).map(|v| v.version.as_str()))
}

/// The Net over the installed mods. `has` says whether a framework (by its compat.toml name) is installed.
/// `fw` holds the modules frameworks declare (Codeware's), which make no mod a core. With `cand`, overlaps are only
/// looked for between that mod (a **Candidate**) and the others.
pub fn net(mods: &mut [Mod], nl: &List, has: &dyn Fn(&str) -> bool, fw: &BTreeSet<String>, mac: bool, cand: Option<usize>) -> Net {
    let mut n = Net::default();
    // archive cores from the list, with the mods that match its suite globs
    let mut suite: Vec<Option<usize>> = vec![None; mods.len()];     // mod -> the core mod it belongs to
    let mut cores: Vec<(usize, &Core)> = vec![];
    let mut patch = vec![false; mods.len()];                        // an add-on of an archive core, which patches its whole suite
    for c in &nl.core {
        let found: Vec<usize> = (0..mods.len()).filter(|&i| mods[i].entries.iter().any(|u| c.detect.iter().any(|d| wild(d, u)))).collect();
        let core = |u: &str| nl.core.iter().any(|k| k.detect.iter().any(|d| wild(d, u)));       // a core's own file is no suite mod, whatever a glob says
        let users: Vec<usize> = (0..mods.len()).filter(|i| !found.contains(i) && mods[*i].entries.iter().any(|u| !core(u) && c.suite.iter().any(|s| wild(&s.detect, u)))).collect();
        if found.is_empty() {
            for &i in &users {
                n.breaks.push(Break { at: i, entry: mods[i].entries[0].clone(), name: mods[i].name.clone(), why: format!(
                    "It's part of {}'s suite and needs {}, which isn't installed. Install it{}, or remove this one too.", c.name, c.name, c.nexus_id.map_or(String::new(), |id| format!(" (nexusmods.com/cyberpunk2077/mods/{id})"))) });
            }
            continue
        }
        for &i in found.iter().chain(&users) { suite[i] = Some(found[0]) }
        for &i in &users { patch[i] = mods[i].entries.iter().any(|u| c.detect.iter().any(|d| addon(u, d))) }
        cores.push((found[0], c));
        for &i in &found { mods[i].facts.read_archives() }
        let all: Vec<&String> = found.iter().flat_map(|&i| &mods[i].entries).collect();
        let copies = c.detect.iter().map(|d| all.iter().filter(|u| wild(d, u)).map(ToString::to_string).collect::<Vec<_>>()).find(|v| v.len() > 1);
        if let Some(e) = copies {
            let at = found.iter().copied().find(|&i| mods[i].entries.contains(&e[1])).unwrap_or(found[0]);
            n.breaks.push(Break { at, entry: e[1].clone(), name: c.name.clone(), why: format!("{} is installed twice ({}). Keep one copy: remove the older one.", c.name, list(&e)) });
        }
        let have = version(c, &mods[found[0]]);
        for &i in &users {
            let Some(min) = c.suite.iter().find(|s| mods[i].entries.iter().any(|u| wild(&s.detect, u))).and_then(|s| s.min.as_deref()) else { continue };
            if let Some(h) = have && cmp_ver(h, min).is_lt() {
                n.breaks.push(Break { at: i, entry: mods[i].entries[0].clone(), name: mods[i].name.clone(), why: format!("It needs {} {min} or newer, and {h} is installed: update {}.", c.name, c.name) });
            }
        }
        for f in c.needs.iter().filter(|f| !has(f) || mac && MAC_LACKS.contains(&f.as_str())) {
            let why = if mac { format!("It needs {f}, which macOS doesn't have, so it can't work on a Mac.") } else { format!("It needs {f}, which isn't installed.") };
            n.breaks.push(Break { at: found[0], entry: mods[found[0]].entries[0].clone(), name: c.name.clone(), why });
        }
    }
    // script cores: mods whose modules other mods import
    let mut decl: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, m) in mods.iter().enumerate() { for d in &m.facts.modules { let v = decl.entry(d.as_str()).or_default(); if v.last() != Some(&i) { v.push(i) } } }
    let mut users: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    // a module several mods declare belongs to the one defining most in it; the others add to it (EquipmentEx's add-ons)
    let defs = |i: usize, d: &str| mods[i].facts.defs.iter().filter(|x| x.0.as_deref() == Some(d)).count();
    for (d, v) in decl.iter_mut().filter(|(d, v)| v.len() > 1 && !fw.contains(**d)) {
        v.sort_by_key(|&i| std::cmp::Reverse(defs(i, d)));
        let c = v[0];
        let dup = |i: usize| mods[i].facts.defs.iter().any(|x| x.0.as_deref() == Some(*d) && mods[c].facts.defs.iter().any(|y| y.0 == x.0 && y.1 == x.1));
        users.entry(c).or_default().extend(v[1..].iter().filter(|&&i| !dup(i)));
    }
    let owner = |p: &str| { let mut q = p; loop { if fw.contains(q) { return None } else if let Some(v) = decl.get(q) { return Some(v) } q = &q[..q.rfind('.')?] } };
    for (i, m) in mods.iter().enumerate() {
        for (p, _) in &m.facts.imports {
            let p = marker(p).map_or(p.as_str(), |x| x.0);
            if let Some(o) = owner(p) && !o.contains(&i) { users.entry(o[0]).or_default().insert(i); }
        }
    }
    let mut twice: Vec<(usize, usize, String)> = vec![];           // the same class or function in one module, from two mods
    let mut seen: BTreeMap<(Option<&str>, &str), usize> = BTreeMap::new();
    for (i, m) in mods.iter().enumerate() {
        for (module, d) in &m.facts.defs {
            match seen.get(&(module.as_deref(), d.as_str())) {
                Some(&j) if j != i && !twice.iter().any(|t| t.0 == j && t.1 == i) => twice.push((j, i, module.as_ref().map_or_else(|| d.clone(), |m| format!("{m}.{d}")))),
                Some(_) => {}
                None => { seen.insert((module.as_deref(), d.as_str()), i); }
            }
        }
    }
    let mut same = vec![];      // one function (same parameter types) from two mods: redscript 0.5 runs the first; 1.0 refuses
    for (a, b, what) in twice {
        let f = what.contains('(');
        if f && !has("redscript 1.0") { same.push((a.min(b), a.max(b), format!("Both define the function {what}: redscript 0.5 runs one of them for both mods, but redscript 1.0 won't compile the pair."))); continue }
        n.breaks.push(Break { at: b, entry: mods[b].entries[0].clone(), name: mods[b].name.clone(), why: format!(
            "It and {} both define {}{what}, so redscript{} can't compile them together, which stops every script mod. If one is an older copy of the other, remove it.",
            mods[a].name, if f { "the function " } else { "" }, if f { " 1.0" } else { "" }) });
    }
    // on a Mac, mods that need a framework it can't have (off a Mac, check.rs gives a missing framework one row of its own)
    for (i, m) in mods.iter().enumerate().take(if mac { usize::MAX } else { 0 }) {
        let lacks: Vec<String> = m.facts.uses.iter().filter(|f| MAC_LACKS.contains(f)).map(ToString::to_string).collect();
        if lacks.is_empty() { continue }
        n.breaks.push(Break { at: i, entry: m.entries.first().cloned().unwrap_or_default(), name: m.name.clone(), why: format!("It needs {}, which macOS doesn't have, so it can't work on a Mac.", list(&lacks)) });
    }
    for (&c, us) in &users {
        suite[c] = suite[c].or(Some(c));
        for &u in us { suite[u] = suite[u].or(Some(c)) }
    }
    // rows for the cores
    for (&c, us) in &users {
        let m = &mods[c];
        let v = m.facts.modules.iter().filter_map(|d| marker(d).map(|x| x.1)).max_by(|a, b| cmp_ver(a, b)).map(|v| format!(", version {v} (from its version markers)"))
            .or_else(|| m.version.as_ref().map(|v| format!(", version {v} (from MO2)")));
        let mut lines: Vec<String> = us.iter().map(|&u| format!("Needed by {}", mods[u].name)).collect();
        lines.sort();
        if let Some((r, why)) = &m.reach { lines.push(format!("The list counts it as {}: {why}", reach(*r))) }
        n.cores.push(Row { title: format!("{}: script core, {}{}, {}", m.name, reach(m.reach()), v.unwrap_or_default(), count(us.len(), "suite mod")), lines, mods: [c].into_iter().chain(us.iter().copied()).collect() });
    }
    for &(c, core) in &cores {
        let ids: Vec<usize> = (0..mods.len()).filter(|&i| i != c && suite[i] == Some(c) && !mods[c].entries.iter().all(|e| mods[i].entries.contains(e))).collect();
        let us: Vec<String> = ids.iter().map(|&i| format!("Needed by {}", mods[i].name)).collect();
        let r = core.reach.unwrap_or_else(|| mods[c].reach());
        n.cores.push(Row { title: format!("{}: archive core, {}{}, {}", core.name, reach(r), version(core, &mods[c]).map(|v| format!(", version {v}")).or_else(|| mods[c].version.as_ref().map(|v| format!(", version {v} (from MO2)"))).unwrap_or_default(), count(us.len(), "suite mod")), lines: [us, vec![format!("Listed from {}, {}", core.source, core.date)]].concat(), mods: [c].into_iter().chain(ids).collect() });
    }
    n.cores.sort_by_key(|r| r.title.to_lowercase());
    // overlaps: every engine-reaching mod against the others, contained mods within their own suite, and every Mods menu mod's archives against all
    let (engine, menu): (Vec<bool>, Vec<bool>) = mods.iter().map(|m| (m.reach() == Reach::Engine, m.menu)).unzip();
    (n.engine, n.menu) = (engine.iter().filter(|e| **e).count(), menu.iter().filter(|m| **m).count());
    // a Candidate is checked against every mod, since one mod against the rest is cheap and its overlaps are the point
    let pair = |i: usize, j: usize| match cand { Some(c) => i == c || j == c, None => engine[i] && engine[j] || suite[i].is_some() && suite[i] == suite[j] || menu[i] || menu[j] };
    for i in (0..mods.len()).filter(|&i| cand.is_some() || menu[i] || engine[i] || suite[i].is_some()) { mods[i].facts.read_archives() }
    // the other mods keep only the game files a Mods menu mod also holds, and their archives stay unread for the Pre-install check
    let theirs: std::collections::HashSet<u64> = mods.iter().filter(|m| m.menu).flat_map(|m| m.facts.files.keys().copied()).collect();
    for f in mods.iter_mut().map(|m| &mut m.facts).filter(|_| !theirs.is_empty()) {
        for (rel, p) in &f.archives {
            for h in index_file(p).into_iter().flat_map(|x| x.0).filter(|h| theirs.contains(h)) { f.files.entry(h).or_insert_with(|| rel.clone()); }
        }
    }
    overlaps(mods, &pair, cand.is_none(), &|i, j| patch[i] != patch[j] && !menu[i] && !menu[j], &mut n);   // a Mods menu mod is in no suite to patch
    // Mods menu mods whose compiled scripts or tweaks can't be read, when there are script or tweak mods to check them against
    let code: Vec<String> = mods.iter().filter(|m| m.facts.compiled).map(|m| m.name.clone()).collect();
    if !code.is_empty() && mods.iter().flat_map(|m| &m.entries).map(|u| u.to_ascii_lowercase()).any(|u| ["r6/scripts/", "r6/tweaks/"].iter().any(|d| u.starts_with(d))) {
        let one = code.len() == 1;
        n.notice = Some(format!("{} {} compiled scripts or tweaks, which the app can't read, so it can't check {} against your script and tweak mods.",
                                list(&code), if one { "ships" } else { "ship" }, if one { "it" } else { "them" }));
    }
    for (i, j, l) in same {
        match n.overlaps.iter_mut().find(|r| r.mods == [i, j]) {
            Some(r) => r.lines.push(l),
            None => n.overlaps.push(Row { title: format!("{} and {}", mods[i].name, mods[j].name), lines: vec![l], mods: vec![i, j] }),
        }
    }
    n
}

/// Frameworks the Mac game can't load (the RED Modding wiki's "Modding on macOS"): only redscript runs there.
pub const MAC_LACKS: [&str; 5] = ["RED4ext", "Cyber Engine Tweaks", "ArchiveXL", "TweakXL", "Codeware"];

type Pair<T> = (T, T);

fn reach(r: Reach) -> &'static str { if r == Reach::Engine { "engine-reaching" } else { "contained" } }

/// The **Overlaps** between mods that `pair` says to compare: the same method replaced twice (a wrap that never calls
/// the original counts as a replace), the same CET Override, the same record field set twice, the same game file in
/// two archives (no winner named when one is a **Mods menu mod**'s), and (between any two mods when `all`, since adding
/// is no reach, else the pairs `pair` allows) the same method or field added to a class twice. A method one mod
/// replaces and another wraps is a detail line under the replacing mod; two wraps chain safely and aren't shown.
/// `meant` tells pairs whose shared archive files are by design, such as a core's camo add-on and the items it recolours.
fn overlaps(mods: &[Mod], pair: &dyn Fn(usize, usize) -> bool, all: bool, meant: &dyn Fn(usize, usize) -> bool, n: &mut Net) {
    let mut by: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();
    let mut detail: BTreeMap<usize, (Vec<String>, BTreeSet<usize>)> = BTreeMap::new();
    let mut targets: BTreeMap<&str, Vec<(usize, Hook, &Loc)>> = BTreeMap::new();
    for (i, m) in mods.iter().enumerate() { for (h, t, l) in &m.facts.hooks { targets.entry(t).or_default().push((i, *h, l)) } }
    for (t, v) in &targets {
        for (k, &(i, hi, li)) in v.iter().enumerate() {
            for &(j, hj, lj) in &v[k + 1..] {
                if i == j || !pair(i, j) { continue }
                let line = match (hi, hj) {
                    (Hook::Wrap, Hook::Wrap) => continue,
                    (Hook::Replace, Hook::Wrap) | (Hook::Wrap, Hook::Replace) => {
                        let (r, w, lw) = if hi == Hook::Replace { (i, j, lj) } else { (j, i, li) };
                        let d = detail.entry(r).or_default();
                        d.0.push(format!("{t}: {} wraps it ({lw}), so its code runs around {}'s version, not the game's.", mods[w].name, mods[r].name));
                        d.1.insert(w);
                        continue
                    }
                    (Hook::Shadow, Hook::Wrap) | (Hook::Wrap, Hook::Shadow) => {
                        let ((s, ls), (w, lw)) = if hi == Hook::Shadow { ((i, li), (j, lj)) } else { ((j, lj), (i, li)) };
                        format!("{} wraps {t} without ever calling the original ({ls}), so {}'s wrap of it ({lw}) is skipped whenever {}'s runs first.", mods[s].name, mods[w].name, mods[s].name)
                    }
                    _ => {
                        let notes: String = [(i, hi), (j, hj)].into_iter().filter(|x| x.1 == Hook::Shadow).map(|x| format!(" {}'s wrap never calls the original, so it acts as a replace.", mods[x.0].name)).collect();
                        format!("Both replace {t} ({li}; {lj}): only one of them takes effect.{notes}")
                    }
                };
                by.entry((i.min(j), i.max(j))).or_default().push(line);
            }
        }
    }
    let mut adds: BTreeMap<&str, Vec<(usize, &Loc)>> = BTreeMap::new();
    for (i, m) in mods.iter().enumerate() { for (a, l) in &m.facts.adds { adds.entry(a).or_default().push((i, l)) } }
    for (a, v) in &adds {
        for (k, &(i, li)) in v.iter().enumerate() { for &(j, lj) in &v[k + 1..] { if i != j && (all || pair(i, j)) {
            by.entry((i.min(j), i.max(j))).or_default().push(match a.split_once('(') {
                Some((m, _)) => format!("Both add the method {m} ({li}; {lj}), which redscript warns might cause a runtime error."),
                None => format!("Both add the field {a} ({li}; {lj}): only one of them takes effect."),
            });
        } } }
    }
    let mut cet: BTreeMap<&str, Vec<(usize, &Loc)>> = BTreeMap::new();
    for (i, m) in mods.iter().enumerate() { for (t, l) in &m.facts.cet { cet.entry(t).or_default().push((i, l)) } }
    for (t, v) in &cet {
        for (k, &(i, li)) in v.iter().enumerate() { for &(j, lj) in &v[k + 1..] { if i != j && pair(i, j) {
            by.entry((i.min(j), i.max(j))).or_default().push(format!("Both Override {t} in Cyber Engine Tweaks ({li}; {lj}): if either skips the original, the other's change is lost."));
        } } }
    }
    let mut recs: BTreeMap<(&str, &str), Vec<(usize, &Loc)>> = BTreeMap::new();
    for (i, m) in mods.iter().enumerate() { for r in m.facts.records.iter().filter(|r| r.set) { recs.entry((&r.record, &r.field)).or_default().push((i, &r.at)) } }
    for ((r, f), v) in &recs {
        for (k, &(i, li)) in v.iter().enumerate() { for &(j, lj) in &v[k + 1..] { if i != j && pair(i, j) {
            by.entry((i.min(j), i.max(j))).or_default().push(format!("Both set {r}.{f} ({li}; {lj}): only one value takes effect."));
        } } }
    }
    let mut shared: BTreeMap<(Pair<usize>, Pair<&str>), usize> = BTreeMap::new();    // mod pair, archive pair -> files
    let mut owners: BTreeMap<u64, Vec<(usize, &str)>> = BTreeMap::new();
    for (i, m) in mods.iter().enumerate() { for (h, a) in &m.facts.files { owners.entry(*h).or_default().push((i, a)) } }
    for v in owners.values() {
        for (k, &(i, a)) in v.iter().enumerate() { for &(j, b) in &v[k + 1..] { if i != j && pair(i, j) && !meant(i, j) {
            *shared.entry(if i < j { ((i, j), (a, b)) } else { ((j, i), (b, a)) }).or_default() += 1;
        } } }
    }
    for ((ij, (a, b)), c) in shared.into_iter().filter(|((ij, (a, b)), _)| mods[ij.0].menu || mods[ij.1].menu || !addon(a, b)) {      // a Mods menu mod is no add-on, whatever its name
        let (fa, fb) = (a.rsplit('/').next().unwrap_or(a), b.rsplit('/').next().unwrap_or(b));
        let win = if fa.as_bytes() <= fb.as_bytes() { fa } else { fb };
        let how = match (mods[ij.0].menu, mods[ij.1].menu) {          // which copy a Mods menu mod's archive meets isn't known
            (false, false) => format!("{win} loads first and wins."),
            (x, y) => format!("only one copy takes effect, and which one isn't known for Mods menu mods.{}", if x && y { " The game allows only one replacer of a file to be active." } else { "" }),
        };
        by.entry(ij).or_default().push(format!("{fa} and {fb} hold {c} of the same game files: {how}"));
    }
    for ((i, j), lines) in by { n.overlaps.push(Row { title: format!("{} and {}", mods[i].name, mods[j].name), lines, mods: vec![i, j] }) }
    for (r, (mut lines, ws)) in detail {
        lines.sort();
        lines.dedup();
        n.details.push(Row { title: format!("{} replaces {} that other mods wrap", mods[r].name, count(lines.len(), "method")), lines, mods: [r].into_iter().chain(ws).collect() });
    }
}

/// Is one archive an add-on or patch of the other, by name? "x_armor_pads_addon_elbow" builds on "x_armor_pads", so their
/// shared files are meant. The same words with only a load-order prefix ("zz_X" and "X") are two copies, not an add-on.
fn addon(a: &str, b: &str) -> bool {
    let words = |p: &str| -> Vec<String> {
        let f = p.rsplit('/').next().unwrap_or(p).to_lowercase();
        f.split('.').next().unwrap_or("").split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty() && !w.bytes().all(|b| b.is_ascii_digit() || b == b'z')).map(str::to_string).collect()
    };
    let (a, b) = (words(a), words(b));
    let (short, long) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    short.len() < long.len() && !short.is_empty() && long.windows(short.len()).any(|w| w == short.as_slice())
}

/// The game's own files: the path hashes in every archive under archive/pc/content and archive/pc/ep1.
pub fn game_files(game: &Path) -> BTreeSet<u64> {
    ["archive/pc/content", "archive/pc/ep1"].iter().filter_map(|d| resolve(game, d)).flat_map(|d| files(&d)).filter(|p| ext(p, &["archive"]))
        .filter_map(|p| index_file(&p)).flat_map(|x| x.0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_list_is_valid() { List::parse(BUILT_IN).unwrap(); }

    #[test]
    fn markers() {
        assert_eq!(marker("DigitalVixenCore.Api4_9_14"), Some(("DigitalVixenCore", "4.9.14".into())));
        assert_eq!(marker("RedscriptConfigFramework.Api3_2_1"), Some(("RedscriptConfigFramework", "3.2.1".into())));
        assert_eq!(marker("Foo.Bar"), None);
        assert_eq!(marker("Foo.V2"), None);
        let decl = ["DigitalVixenCore", "DigitalVixenCore.Api4_9_9", "DigitalVixenCore.Api4_9_12"];
        assert_eq!(missing(&["DigitalVixenCore.Api4_9_14".into(), "RedFunctions".into()], &decl),
            "It needs DigitalVixenCore 4.9.14 or newer (the installed copy goes up to 4.9.12): update or install it, or remove this one too. \
             It builds on RedFunctions, which no installed mod provides: install or put back the mod that does, or remove this one too.");
    }

    #[test]
    fn tweak_records() {
        let t = "Character.Player_Primary_Stats_Base:\n  statModifiers:\n    - !append Character.X\n  level: 5 # comment\n\
                 MyMod.Thing:\n  $type: gamedataItem_Record\n  quality: Quality.Rare\n\
                 Items.Flat.price: 100\n";
        let r = tweaks("r6/tweaks/a.yaml", t);
        let v: Vec<(&str, &str, bool, usize)> = r.iter().map(|r| (r.record.as_str(), r.field.as_str(), r.set, r.at.line)).collect();
        assert_eq!(v, [("Character.Player_Primary_Stats_Base", "statModifiers", false, 2), ("Character.Player_Primary_Stats_Base", "level", true, 4), ("Items.Flat", "price", true, 8)]);
    }

    #[test]
    fn cet_overrides() {
        let v = overrides("m/init.lua", "Observe('A', 'B', f)\n  Override(\"MinimapContainerController\", \"CreateMappinUIProfile\", function(self, w) end)\n\
            Override('InteractionUIBase', 'OnDialogsData', function(self, value, wrappedMethod)\n  wrappedMethod(value)\nend)\n");
        assert_eq!(v, [("MinimapContainerController.CreateMappinUIProfile".to_string(), Loc { file: "m/init.lua".into(), line: 2 })]);
    }

    #[test]
    fn archive_index() {
        let mut b = b"RDAR\x0c\0\0\0".to_vec();
        b.extend(40u64.to_le_bytes());
        b.extend([0; 24]);
        let mut ih = [0u8; 28];
        ih[16..20].copy_from_slice(&2u32.to_le_bytes());
        b.extend(ih);
        for h in [7u64, 9] { b.extend(h.to_le_bytes()); b.extend([0; 48]) }
        let (hs, fp) = index(&mut &b[..], |r, n| io::copy(&mut r.take(n), &mut io::sink())).unwrap();
        assert_eq!(hs, [7, 9]);
        assert_ne!(fp, 0);
    }

    fn m(name: &str, f: impl FnOnce(&mut Facts)) -> Mod { let mut m = Mod { name: name.into(), entries: vec![format!("r6/scripts/{name}")], ..Default::default() }; f(&mut m.facts); m }

    #[test]
    fn overlaps_and_details() {
        let s = |code: &str| crate::check::reds(code);
        let mut mods = vec![
            m("SortA", |f| f.script("r6/scripts/SortA/a.reds", &s("@replaceMethod(NewItemCompareBuilder)\npublic func QualityAsc() {}\n"))),
            m("SortB", |f| f.script("r6/scripts/SortB/b.reds", &s("@replaceMethod(NewItemCompareBuilder)\n\npublic func QualityAsc() {}\n"))),
            m("Wrapper", |f| f.script("r6/scripts/Wrapper/w.reds", &s("@wrapMethod(NewItemCompareBuilder)\npublic func QualityAsc() { wrappedMethod(); }\n@wrapMethod(X)\nfunc Y() { if a { wrappedMethod(); } }\n"))),
            m("Wrapper2", |f| f.script("r6/scripts/Wrapper2/w.reds", &s("@wrapMethod(X)\nfunc Y() -> Bool { return wrappedMethod(); }\n"))),
            m("Plain", |f| f.script("r6/scripts/Plain/p.reds", &s("@addMethod(X)\nfunc Z() {}\n"))),
        ];
        let n = net(&mut mods, &List::parse("schema = 1\nupdated = \"x\"").unwrap(), &|_| true, &BTreeSet::new(), false, None);
        assert_eq!(n.engine, 4);
        assert_eq!(n.overlaps, [Row { title: "SortA and SortB".into(), lines: vec![
            "Both replace NewItemCompareBuilder.QualityAsc (r6/scripts/SortA/a.reds line 1; r6/scripts/SortB/b.reds line 1): only one of them takes effect.".into()], mods: vec![0, 1] }]);
        assert_eq!(n.details.len(), 2, "each replacing mod gets the wrapper as a detail; two wraps aren't shown");
        assert!(n.details[0].lines[0].starts_with("NewItemCompareBuilder.QualityAsc: Wrapper wraps it (r6/scripts/Wrapper/w.reds line 1)"));
    }

    #[test]
    fn wraps_that_never_call_the_original() {
        let s = |code: &str| crate::check::reds(code);
        let mut mods = vec![
            m("Cut", |f| f.script("r6/scripts/Cut/c.reds", &s("@wrapMethod(A)\nfunc B() -> Bool {\n  return true; // wrappedMethod() is never called\n}\n@wrapMethod(C)\nfunc D() { if x { } }\n"))),
            m("Chain", |f| f.script("r6/scripts/Chain/w.reds", &s("@wrapMethod(A)\nfunc B() -> Bool { return wrappedMethod(); }\n"))),
            m("Swap", |f| f.script("r6/scripts/Swap/r.reds", &s("@replaceMethod(C)\nfunc D() {}\n"))),
            m("Ctor", |f| f.script("r6/scripts/Ctor/k.reds", &s("@wrapConstructor(C)\nfunc New() {}\n"))),
            m("Cut2", |f| f.script("r6/scripts/Cut2/c.reds", &s("@wrapGlobal\nfunc G() {}\n"))),
            m("Cut3", |f| f.script("r6/scripts/Cut3/c.reds", &s("@wrapGlobal\nfunc G() {}\n"))),
        ];
        assert_eq!(mods[0].facts.hooks.iter().map(|h| h.0).collect::<Vec<_>>(), [Hook::Shadow, Hook::Shadow]);
        assert_eq!(mods[3].facts.hooks[0].0, Hook::Wrap, "a constructor wrap has no wrappedMethod() to call");
        let n = net(&mut mods, &List::EMPTY, &|_| true, &BTreeSet::new(), false, None);
        let lines: Vec<(&str, &str)> = n.overlaps.iter().flat_map(|r| r.lines.iter().map(|l| (r.title.as_str(), l.as_str()))).collect();
        assert_eq!(lines, [
            ("Cut and Chain", "Cut wraps A.B without ever calling the original (r6/scripts/Cut/c.reds line 1), so Chain's wrap of it (r6/scripts/Chain/w.reds line 1) is skipped whenever Cut's runs first."),
            ("Cut and Swap", "Both replace C.D (r6/scripts/Cut/c.reds line 5; r6/scripts/Swap/r.reds line 1): only one of them takes effect. Cut's wrap never calls the original, so it acts as a replace."),
            ("Cut2 and Cut3", "Both replace G (r6/scripts/Cut2/c.reds line 1; r6/scripts/Cut3/c.reds line 1): only one of them takes effect. Cut2's wrap never calls the original, so it acts as a replace. Cut3's wrap never calls the original, so it acts as a replace.")]);
    }

    #[test]
    fn added_methods_and_fields() {
        let s = |code: &str| crate::check::reds(code);
        let mut mods = vec![
            m("Knives", |f| f.script("r6/scripts/Knives/k.reds", &s("@addMethod(Reaction)\nprivate func Silenced(e: ref<Stim>, opt n: Int32) -> Bool { return true; }\n\
                @addField(Reaction)\npublic let quiet: Bool;\n@addMethod(Reaction)\nfunc Odd(a: Int32) {}\n"))),
            m("Stealth", |f| f.script("r6/scripts/Stealth/s.reds", &s("@if(!ModuleExists(\"Knives\"))\n@addMethod(Reaction)\nprivate func Silenced(e: ref<Stim>, opt n: Int32) -> Bool { return false; }\n"))),
            m("Other", |f| f.script("r6/scripts/Other/o.reds", &s("@addMethod(Reaction)\nprivate func Silenced(ev:   ref<Stim>, opt x: Int32) -> Bool { return false; }\n\
                @addField(Reaction) let quiet: Bool;\n@addMethod(Reaction)\nfunc Odd(a: Float) {}\n"))),
        ];
        assert!(mods[1].facts.adds.is_empty(), "a stand-in under @if(!ModuleExists) only compiles when the other mod is missing");
        let n = net(&mut mods, &List::EMPTY, &|_| true, &BTreeSet::new(), false, None);
        assert_eq!(n.engine, 0, "adding is no reach, yet the two are still compared");
        assert_eq!(n.overlaps, [Row { title: "Knives and Other".into(), mods: vec![0, 2], lines: vec![
            "Both add the method Reaction.Silenced (r6/scripts/Knives/k.reds line 1; r6/scripts/Other/o.reds line 1), which redscript warns might cause a runtime error.".into(),
            "Both add the field Reaction.quiet (r6/scripts/Knives/k.reds line 3; r6/scripts/Other/o.reds line 3): only one of them takes effect.".into()] }],
            "Odd(Int32) and Odd(Float) are overloads, not the same method");
        assert!(n.breaks.is_empty());
        let only = |c| net(&mut mods.clone(), &List::EMPTY, &|_| true, &BTreeSet::new(), false, Some(c)).overlaps.len();
        assert_eq!((only(1), only(2)), (0, 1), "a Candidate is compared with every mod, and only with them");
    }

    #[test]
    fn script_cores_and_twice() {
        let s = |code: &str| crate::check::reds(code);
        let mut mods = vec![
            m("DVCore", |f| f.script("r6/scripts/DVCore/a.reds", &s("module DigitalVixenCore.Api4_9_17\nmodule X\n"))),
            m("DVCore2", |f| { f.script("r6/scripts/DVCore/b.reds", &s("module DigitalVixenCore\npublic class Hub {}\n")) }),
            m("Combat", |f| f.script("r6/scripts/Combat/c.reds", &s("import DigitalVixenCore.Api4_9_14\nimport DigitalVixenCore.*\n"))),
            m("OldCopy", |f| f.script("r6/scripts/OldCopy/b.reds", &s("module DigitalVixenCore\npublic class Hub {}\n"))),
        ];
        let n = net(&mut mods, &List::parse("schema = 1\nupdated = \"x\"").unwrap(), &|_| true, &BTreeSet::new(), false, None);
        assert!(n.cores.iter().any(|c| c.title == "DVCore2: script core, contained, 1 suite mod" && c.lines == ["Needed by Combat"]), "{:?}", n.cores);
        assert_eq!(n.breaks.len(), 1);
        assert!(n.breaks[0].name == "OldCopy" && n.breaks[0].why.starts_with("It and DVCore2 both define DigitalVixenCore.Hub"));
    }

    #[test]
    fn one_function_from_two_mods() {
        // Pre-2.0 Skill Checks and its companion Pre-2.0 Access Point Scaling (Nexus 17074, 17225) share this helper, outside any module
        let helper = |c: &str, t: &str| crate::check::reds(&format!("public class {c} extends ScriptableSystem {{\n  private func OnAttach() -> Void {{ PrepRegisterListener(this); }}\n}}\n\
            @if(ModuleExists(\"ModSettingsModule\"))\npublic func PrepRegisterListener(listener: ref<IScriptable>) {{\n  ModSettings.RegisterListenerToClass(listener);\n}}\n\
            @if(!ModuleExists(\"ModSettingsModule\"))\npublic func PrepRegisterListener(listener: ref<IScriptable>) {{ }}\nfunc Odd(a: {t}) {{}}\n"));
        let mods = vec![
            m("Pre-2p0SkillChecks", |f| f.script("r6/scripts/Pre-2p0SkillChecks/Pre-2p0_Skill_Checks.reds", &helper("Pre2p0SkillChecksSettings", "Int32"))),
            m("Pre-2p0AccessPointScaling", |f| f.script("r6/scripts/Pre-2p0AccessPointScaling/a.reds", &helper("Pre2p0AccessPointSettings", "Float"))),
        ];
        let run = |v1: bool| net(&mut mods.clone(), &List::EMPTY, &|f| v1 || f != "redscript 1.0", &BTreeSet::new(), false, None);
        let n = run(false);
        assert!(n.breaks.is_empty(), "redscript 0.5 compiles them: {:?}", n.breaks);
        assert_eq!(n.overlaps.iter().map(|r| (r.title.as_str(), r.lines.clone())).collect::<Vec<_>>(), [("Pre-2p0SkillChecks and Pre-2p0AccessPointScaling",
            vec!["Both define the function PrepRegisterListener(ref<IScriptable>): redscript 0.5 runs one of them for both mods, but redscript 1.0 won't compile the pair.".to_string()])],
            "Odd(Int32) and Odd(Float) are overloads");
        let n = run(true);
        assert_eq!(n.breaks.len(), 1);
        assert!(n.breaks[0].why.starts_with("It and Pre-2p0SkillChecks both define the function PrepRegisterListener(ref<IScriptable>), so redscript 1.0 can't"), "{}", n.breaks[0].why);
    }

    #[test]
    fn a_suite_add_on_still_overlaps_a_mods_menu_mod() {
        let nl = List::parse("schema = 1\nupdated = \"x\"\n[[core]]\nname = \"Core\"\ndetect = [\"archive/pc/mod/Core.archive\"]\n\
                              suite = [{ detect = \"archive/pc/mod/Core_*.archive\" }]\nsource = \"x\"\ndate = \"x\"\n").unwrap();
        let held = |name: &str, rel: &str, menu: bool| { let mut m = Mod { name: name.into(), entries: [rel.to_string()].into_iter().filter(|_| !menu).collect(), menu, ..Default::default() }; m.facts.archive(rel, &[7], 1); m };
        let mut mods = vec![held("Core", "archive/pc/mod/Core.archive", false), held("Core_camo", "archive/pc/mod/Core_camo.archive", false), held("Paint (Mods menu 1)", "Paint/Core_paint.archive", true)];
        let n = net(&mut mods, &nl, &|_| true, &BTreeSet::new(), false, None);
        assert_eq!(n.overlaps.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Core and Paint (Mods menu 1)", "Core_camo and Paint (Mods menu 1)"],
                   "the add-on's shared files are meant for its suite, not for a Mods menu mod, even one named like an add-on");
    }

    #[test]
    fn a_mac_mod_without_entries_is_no_crash() {
        let mut m = Mod { name: "Loose".into(), ..Default::default() };
        m.facts.add("archive/pc/mod/x.xl", &[]);
        let n = net(&mut [m], &List::EMPTY, &|_| true, &BTreeSet::new(), true, Some(0));
        assert!(n.breaks[0].why.contains("ArchiveXL") && n.breaks[0].entry.is_empty());
    }
}
