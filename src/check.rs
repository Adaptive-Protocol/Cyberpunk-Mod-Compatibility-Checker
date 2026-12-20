//! The compatibility manifest, the install scan and the verdicts.
//! Read-only: nothing here writes, moves or deletes a file (that's remove.rs, and only when the user asks).
use crate::remove::Backup;
use serde::Deserialize;
use std::{cmp::Ordering, collections::{BTreeMap, BTreeSet, HashSet}, fs, io::{BufReader, Read, Seek, SeekFrom}, path::{Path, PathBuf}, sync::LazyLock, time::SystemTime};

pub const BUILT_IN: &str = include_str!("../compat.toml");
/// The built-in list, parsed once.
static BUILT: LazyLock<Manifest> = LazyLock::new(|| Manifest::parse(BUILT_IN).expect("built-in compat.toml is valid"));

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: u32,
    pub updated: String,
    #[serde(default)] pub build: Vec<Build>,
    #[serde(default)] pub framework: Vec<Entry>,
    #[serde(default, rename = "mod")] pub mods: Vec<Entry>,
    #[serde(default)] pub pattern: Vec<Pattern>,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Build { pub game: String, #[serde(default)] pub confirmed: bool }

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub nexus_id: u32,
    pub detect: Vec<String>,
    #[serde(default)] pub parts: Vec<String>,          // other files it needs to load, such as its loader in bin/x64
    #[serde(default)] pub vcredist: Option<String>,    // lowest Microsoft Visual C++ runtime it runs on (Windows)
    #[serde(default)] pub build_locked: bool,
    #[serde(default)] pub min: BTreeMap<String, String>,
    #[serde(default)] pub needs: Vec<String>,
    #[serde(default)] pub notes: Vec<Note>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Note { pub build: String, pub text: String, pub source: String, pub date: String }

/// A known clash between files, such as an old version left behind next to its replacement: red when every path in
/// `all` is installed and none in `none` is. A path through an .archive names a game file inside it (see `inner`), and
/// one with a `|` reads a file's first lines (see `marked`).
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Pattern {
    pub name: String,
    pub all: Vec<String>,
    #[serde(default)] pub none: Vec<String>,
    #[serde(default)] pub build: Option<String>,       // only on this game build
    #[serde(default)] pub nexus_id: Option<u32>,
    #[serde(default)] pub remove: Vec<String>,         // the leftover files Back up and remove offers to take out
    pub text: String,
    pub source: String,
    pub date: String,
}

impl Pattern {
    /// Does it read a file's first lines? Then apps before 2.1.0 never match it.
    pub fn reads(&self) -> bool { self.all.iter().any(|x| marked(x).is_some()) }
}

/// The mod's Nexus page. Built from the numeric id, so a manifest can never point a link anywhere else.
pub fn nexus_url(id: u32) -> String { format!("https://www.nexusmods.com/cyberpunk2077/mods/{id}") }

/// A path that stays inside the game folder on every OS: relative, no `.` or `..`, no drive. `*` matches within a name.
pub(crate) fn inside(p: &str) -> bool {
    !p.starts_with(['/', '\\']) && p.split(['/', '\\']).all(|s| !s.is_empty() && s != "." && s != ".." && !s.contains(':'))
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let m: Self = toml::from_str(text).map_err(|e| e.message().to_string())?;
        if m.schema != 1 { return Err(format!("unsupported schema {}", m.schema)) }
        let outside = |name: &str, p: &String| format!("{name}: path {p:?} must stay inside the game folder");
        let mut known: Vec<&str> = vec![];
        for (i, e) in m.entries().enumerate() {
            if e.nexus_id == 0 || e.detect.is_empty() { return Err(format!("{}: needs a nexus_id and a detect path", e.name)) }
            if let Some(p) = e.detect.iter().chain(&e.parts).find(|p| !inside(p)) { return Err(outside(&e.name, p)) }
            if let Some(n) = e.needs.iter().find(|n| !known.contains(&n.as_str())) {
                return Err(format!("{}: needs {n:?}, which isn't a framework listed above it", e.name))
            }
            if i < m.framework.len() { known.push(&e.name) }
        }
        for p in &m.pattern {
            if p.all.is_empty() || p.nexus_id == Some(0) { return Err(format!("{}: a pattern needs paths in `all` and a real nexus_id", p.name)) }
            if let Some(x) = p.all.iter().chain(&p.none).chain(&p.remove).find(|x| !inside(x)) { return Err(outside(&p.name, x)) }
            // older apps take a `|` path for a file that isn't there: harmless in `all` (no match), not elsewhere
            if let Some(x) = p.none.iter().chain(&p.remove).find(|x| x.contains('|')).or_else(|| p.all.iter().find(|x| marked(x).is_some_and(|m| m.2.is_empty() || inner(x).is_some()))) {
                return Err(format!("{}: {x:?} isn't a path this list can use: `file|text` belongs in `all`, with some text, outside archives", p.name))
            }
            // ...and never match such a pattern, so only there may `remove` name a single file: to them it'd be the whole entry around it
            if p.reads() && let Some(x) = p.remove.iter().find(|x| !whole(x) && !stray(x)) {
                return Err(format!("{}: remove path {x:?} isn't a mod entry, or a single file inside one or in r6/storages", p.name))
            }
        }
        Ok(m)
    }

    /// Every framework, then every mod.
    fn entries(&self) -> impl Iterator<Item = &Entry> { self.framework.iter().chain(&self.mods) }

    /// The built-in list, or a valid `compat.toml` in `dir` with a later `updated` date.
    /// Returns the list, where it came from, and a warning when a copy in `dir` couldn't be read.
    pub fn load(dir: Option<&Path>) -> (Self, &'static str, Option<String>) {
        let built_in = BUILT.clone();
        let Some(path) = dir.map(|d| d.join("compat.toml")).filter(|p| p.is_file()) else { return (built_in, "built in", None) };
        match read(&path, 4 << 20).ok_or_else(|| "unreadable".to_string()).and_then(|b| Self::parse(&String::from_utf8_lossy(&b))) {
            Ok(m) if m.updated > built_in.updated => (m, if cfg!(target_os = "macos") { "from the compat.toml in the app's settings folder" } else { "from the compat.toml next to the app" }, None),
            Ok(_) => (built_in, "built in", None),      // an older copy, such as one Updates took in before this release
            Err(e) => (built_in, "built in", Some(format!("{} couldn't be read ({e}), so the built-in list is used.", path.display()))),
        }
    }
}

/// At most `cap` bytes of a file, so an oversized file can't exhaust memory.
pub fn read(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let mut b = vec![];
    fs::File::open(path).ok()?.take(cap).read_to_end(&mut b).ok()?;
    Some(b)
}

/// The game's hash of a path inside an .archive: FNV-1a 64 of the lowercase path with backslashes.
pub fn hash(p: &str) -> u64 { p.to_lowercase().replace('/', "\\").bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)) }

/// A game file inside archives: (their folder, a glob for their names, the file's hash).
type Inner = (String, String, u64);

/// A pattern path through an .archive, naming a game file inside it: "archive/pc/mod/*.archive/base/x.json" ->
/// ("archive/pc/mod", "*.archive", hash of "base\x.json"). Before 1.4.0 the app saw no such file, so the pattern never matched.
fn inner(p: &str) -> Option<Inner> {
    let p = p.replace('\\', "/");
    let i = p.to_ascii_lowercase().find(".archive/")? + 8;
    let (dir, glob) = p[..i].rsplit_once('/')?;
    Some((dir.to_string(), glob.to_string(), hash(&p[i + 1..])))
}

/// A pattern path that reads a file: "r6/scripts/X/x.reds|text" is (the file, true, "text") and matches when the file's
/// first lines hold the text; "...|!text" is (the file, false, "text") and matches when the file is there and they don't.
/// No file name on Windows holds a `|`. Before 2.1.0 the app saw no file by that name, so the pattern never matched.
pub fn marked(p: &str) -> Option<(&str, bool, &str)> {
    let (f, t) = p.split_once('|')?;
    Some(t.strip_prefix('!').map_or((f, true, t), |t| (f, false, t)))
}

/// Do a file's first lines (its first 4 KB) hold `text`, in any case?
pub fn says(head: &[u8], text: &str) -> bool { String::from_utf8_lossy(&head[..head.len().min(4096)]).to_lowercase().contains(&text.to_lowercase()) }
/// Is `p` a file whose first lines hold `text` (`want`), or don't?
pub fn file_says(p: Option<PathBuf>, want: bool, text: &str) -> bool { p.filter(|p| p.is_file()).and_then(|p| read(&p, 4096)).is_some_and(|b| says(&b, text) == want) }

/// When an .archive's copies of the files in `want` were packed (FILETIME), from its file index; nothing is unpacked.
/// The index sits where the header's u64 at byte 8 points: 28 bytes with the file count at 16, then 56 bytes per file,
/// starting with the path's hash and the time.
fn packed(p: &Path, want: &[u64]) -> Option<Vec<(u64, i64)>> {
    let (mut f, mut h) = (fs::File::open(p).ok()?, [0; 28]);
    f.read_exact(&mut h[..16]).ok()?;
    if &h[..4] != b"RDAR" { return None }
    f.seek(SeekFrom::Start(u64::from_le_bytes(h[8..16].try_into().ok()?))).ok()?;
    f.read_exact(&mut h).ok()?;
    let mut r = BufReader::new(f.take(u64::from(u32::from_le_bytes(h[16..20].try_into().ok()?)) * 56));
    let (mut e, mut v) = ([0; 56], vec![]);
    while r.read_exact(&mut e).is_ok() {
        let k = u64::from_le_bytes(e[..8].try_into().ok()?);
        if want.contains(&k) { v.push((k, i64::from_le_bytes(e[8..16].try_into().ok()?))) }
    }
    Some(v)
}

/// "1.28.6.58207" -> [1, 28, 6, 58207]; anything that isn't a digit separates parts.
fn parts(v: &str) -> Vec<u64> { v.split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok()).collect() }

/// Compares versions with missing parts read as 0, so "2.5" == "2.5.0.0".
pub fn cmp_ver(a: &str, b: &str) -> Ordering {
    let (a, b) = (parts(a), parts(b));
    (0..a.len().max(b.len())).map(|i| a.get(i).unwrap_or(&0).cmp(b.get(i).unwrap_or(&0))).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
}

/// A game patch, as CDPR names it ("2.51" is 2.5 hotfix 1, "2.01" is 2.0 hotfix 1) or as Cyberpunk2077.exe's product version
/// holds it ("2.5.1", or "2.51.0"), as [major, minor, hotfix], so every form compares the same.
pub fn patch(v: &str) -> [u64; 3] {
    let p = parts(v);
    let g = |i: usize| p.get(i).copied().unwrap_or(0);
    let two = v.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).nth(1).is_some_and(|s| s.len() == 2);
    if two && g(2) == 0 { [g(0), g(1) / 10, g(1) % 10] } else { [g(0), g(1), g(2)] }
}

/// A game build as CDPR names it: the exe's product version "2.5.1" is patch "2.51", and "2.5" stays "2.5".
/// The list's keys keep the exe's form, which every published app reads.
pub fn cdpr(v: &str) -> String {
    if v.is_empty() || !v.chars().all(|c| c.is_ascii_digit() || c == '.') { return v.to_string() }
    let [a, b, c] = patch(v);
    if c == 0 { format!("{a}.{b}") } else { format!("{a}.{b}{c}") }
}

/// The game patch a native file says it needs, from its own message "... ensure your game is updated to patch 2.51 or newer"
/// (RED4ext's, in UTF-16), as written there.
pub fn needs_patch(b: &[u8]) -> Option<String> {
    let k: Vec<u8> = "ensure your game is updated to patch ".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let i = b.windows(k.len()).position(|w| w == k)? + k.len();
    let s: String = char::decode_utf16(b[i..].chunks_exact(2).take(12).map(|c| u16::from_le_bytes([c[0], c[1]]))).map_while(Result::ok)
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '.').collect();
    let s = s.trim_end_matches('.');
    s.starts_with(|c: char| c.is_ascii_digit()).then(|| s.to_string())
}

/// Is a native file whose message asks for game patch `need` (see `needs_patch`) too new for game `build`?
pub fn too_new(need: &str, build: &str) -> bool { patch(need) > patch(build) }

/// (file version, product version) from a Windows exe or dll's VS_FIXEDFILEINFO, as four numbers each.
pub fn pe_version(path: &Path) -> Option<([u64; 4], [u64; 4])> { pe_version_in(&read(path, 512 << 20)?) }

/// The same, from the file's bytes.
pub fn pe_version_in(b: &[u8]) -> Option<([u64; 4], [u64; 4])> {
    const SIG: [u8; 8] = [0xBD, 0x04, 0xEF, 0xFE, 0, 0, 1, 0];   // signature + structure version 1.0
    let i = b.windows(8).position(|w| w == SIG)?;
    let d = |k: usize| b.get(i + 8 + 4 * k..i + 12 + 4 * k).map(|s| u64::from(u32::from_le_bytes(s.try_into().unwrap())));
    let four = |hi: u64, lo: u64| [hi >> 16, hi & 0xffff, lo >> 16, lo & 0xffff];
    Some((four(d(0)?, d(1)?), four(d(2)?, d(3)?)))
}

/// The game runtimes a RED4ext plugin was built for. Its Query() fills in PluginInfo::runtime, the game exe's file version
/// as four u16s, with a `mov reg, imm64`. Only values close to `game` count, which keeps unrelated constants out.
fn runtimes(b: &[u8], game: [u64; 4]) -> Vec<[u64; 4]> {
    let mut v: Vec<[u64; 4]> = b.windows(10).filter(|w| matches!(w[0], 0x48 | 0x49) && (0xB8..=0xBF).contains(&w[1])).map(|w| {
        let u = |i: usize| u64::from(u16::from_le_bytes([w[2 + 2 * i], w[3 + 2 * i]]));
        [u(0), u(1), u(2), u(3)]
    }).filter(|r| r[..2] == game[..2] && r[2].abs_diff(game[2]) <= 40 && r[3] >= 1000).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// [2, 5, 0, 0] -> "2.5"; keeps at least `min` parts. Mod versions drop the fourth (build) number.
fn show(v: [u64; 4], min: usize) -> String {
    let n = v.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1).max(min);
    v[..n].iter().map(u64::to_string).collect::<Vec<_>>().join(".")
}

/// Does `name` match `pat`, where `*` stands for any run of characters? Case-insensitive.
pub fn wild(pat: &str, name: &str) -> bool {
    let (pat, name) = (pat.to_lowercase(), name.to_lowercase());
    let mut bits: Vec<&str> = pat.split('*').collect();
    let first = bits.remove(0);
    let Some(mut rest) = name.strip_prefix(first) else { return false };
    let Some(last) = bits.pop() else { return rest.is_empty() };
    for b in bits { match rest.find(b) { Some(i) => rest = &rest[i + b.len()..], None => return false } }
    rest.ends_with(last)
}

/// `rel` under `root`, matching names without regard to case (mods are made on Windows; Linux folders are case-sensitive).
pub fn resolve(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut p = root.to_path_buf();
    for part in rel.split(['/', '\\']).filter(|s| !s.is_empty()) {
        if part == "." || part == ".." { return None }
        let exact = p.join(part);
        p = if !part.contains('*') && exact.exists() { exact } else {
            fs::read_dir(&p).ok()?.flatten().map(|e| e.path()).find(|e| e.file_name().is_some_and(|n| wild(part, &n.to_string_lossy())))?
        };
    }
    Some(p)
}

/// Folders that hold one mod per entry (a folder, or a file such as an .archive). Back up and remove only ever moves
/// a whole entry of one of these, so the game's own files can't be touched.
pub const MOD_DIRS: [&str; 6] = ["bin/x64/plugins/cyber_engine_tweaks/mods", "red4ext/plugins", "r6/scripts", "r6/tweaks", "archive/pc/mod", "mods"];

/// The whole mod entry `rel` points into, as written: "r6/scripts/X/a.reds" -> "r6/scripts/X". An .asi in bin/x64/plugins
/// is an entry of its own. None outside the mod folders.
pub fn unit(rel: &str) -> Option<String> {
    let rel = rel.replace('\\', "/");
    let low = rel.to_ascii_lowercase();                        // same byte offsets as `rel`
    if let Some(f) = low.strip_prefix("bin/x64/plugins/") && !f.contains('/') && f.len() > 4 && f.ends_with(".asi") { return Some(rel) }
    MOD_DIRS.iter().find_map(|d| {
        let first = low.strip_prefix(d)?.strip_prefix('/')?.split('/').next().filter(|f| !f.is_empty())?;
        Some(rel[..d.len() + 1 + first.len()].to_string())
    })
}

/// Is `rel` a whole mod entry?
pub fn whole(rel: &str) -> bool { unit(rel).is_some_and(|u| u.len() == rel.len()) }

/// A **Stray**: a single file a mod keeps outside its own entries, inside another mod's entry or in a folder of
/// r6/storages (RedFileSystem's per-mod data). The only thing but a whole entry that Back up and remove may take.
pub fn stray(rel: &str) -> bool {
    unit(rel).is_some_and(|u| u.len() < rel.len()) || rel.to_ascii_lowercase().strip_prefix("r6/storages/").is_some_and(|t| t.split('/').count() > 1)
}

/// A mod entry's name up to its first dot, lowercase: "archive/pc/mod/!X.archive.xl" -> "!x".
pub fn stem(unit: &str) -> String { unit.rsplit('/').next().unwrap_or("").split('.').next().unwrap_or("").to_lowercase() }
/// The name it goes by across mod folders: its stem past leading load-order marks ("!x" -> "x", so "r6/scripts/X" matches).
/// A `*` stays, and a name of marks alone keeps them.
pub fn key(unit: &str) -> String {
    let s = stem(unit);
    let t = s.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '*');
    if t.is_empty() { s } else { t.to_string() }
}

pub fn files(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> { fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) }
pub fn name(p: &Path) -> String { p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()) }
/// Does `p` end in one of `exts`, such as "dll", in any case?
pub fn ext(p: &Path, exts: &[&str]) -> bool { p.extension().is_some_and(|x| exts.iter().any(|e| x.eq_ignore_ascii_case(e))) }

/// What a mod's script does to a method of the game's: replaces it, wraps it (runs around it), or wraps it without ever
/// calling `wrappedMethod()`, which replaces it in effect and cuts off any wrap applied inside it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hook { Replace, Wrap, Shadow }

/// A redscript file's facts: the module it declares, the modules it has to import (not those under
/// `@if(ModuleExists(..))`) with their lines, the classes and functions ("Name(Int32)") it defines, every name its code uses, the
/// methods it replaces or wraps ("Class.Method", with the line), and the methods and fields it adds to classes
/// ("Class.Method(Int32, Bool)" with the parameter types, which tell overloads apart, or "Class.field"). Definitions
/// and hooks under `@if(!ModuleExists(..))` are left out: they stand in only when another mod is missing.
#[derive(Default, Debug)]
pub struct Reds {
    pub module: Option<String>, pub imports: Vec<String>, pub lines: Vec<usize>,
    pub defs: Vec<String>, pub names: HashSet<String>, pub hooks: Vec<(Hook, String, usize)>, pub adds: Vec<(String, usize)>,
}

/// Does the body after a func (its tokens from `func` on) call `wrappedMethod`?
fn calls(toks: &[(&str, usize)]) -> bool {
    let mut d = 0;
    for &(t, _) in toks {
        match t {
            "{" => d += 1,
            "}" if d <= 1 => return false,
            "}" => d -= 1,
            "wrappedMethod" => return true,
            _ => {}
        }
    }
    false
}

/// "Name(a: Int32, opt b: ref<X>) -> Bool {" -> "(Int32, ref<X>)": a function's parameter types.
fn params(rest: &str) -> String {
    let p = rest.split_once('(').and_then(|(_, r)| r.split_once(')')).map_or("", |x| x.0);
    format!("({})", p.split(',').filter_map(|a| a.split_once(':')).map(|(_, t)| t.split_whitespace().collect::<String>()).collect::<Vec<_>>().join(", "))
}

/// A redscript file in the install: its root, **Mod entry** and path, and its facts.
pub struct Script { pub root: usize, pub unit: String, pub file: String, pub r: Reds }
impl std::ops::Deref for Script { type Target = Reds; fn deref(&self) -> &Reds { &self.r } }

/// Reads a .reds file. Comments and strings are blanked first (keeping lines), so an `import` or a name inside them
/// doesn't count.
pub fn reds(t: &str) -> Reds {
    let (mut code, mut it) = (String::with_capacity(t.len()), t.trim_start_matches('\u{feff}').chars().peekable());
    while let Some(c) = it.next() {
        match (c, it.peek()) {
            ('/', Some('/')) => { it.by_ref().find(|&c| c == '\n'); code.push('\n') }
            ('/', Some('*')) => {
                let mut star = false;
                it.next();
                for c in it.by_ref() {
                    if c == '\n' { code.push('\n') }
                    if star && c == '/' { break }
                    star = c == '*';
                }
            }
            ('"', _) => {
                let mut esc = false;
                for c in it.by_ref() {
                    if c == '\n' { code.push('\n'); break }
                    if c == '"' && !esc { break }
                    esc = c == '\\' && !esc;
                }
                code.push(' ');
            }
            _ => code.push(c),
        }
    }
    let path = |s: &str| s.trim_start().split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).next().unwrap_or("").trim_end_matches('.').to_string();
    let mut r = Reds::default();
    let mut guarded = false;
    for (n, l) in code.lines().enumerate().map(|(n, l)| (n + 1, l.trim())).filter(|(_, l)| !l.is_empty()) {
        let after = |w: &str| l.strip_prefix(w).filter(|r| r.starts_with(char::is_whitespace)).map(path);
        if r.module.is_none() { r.module = after("module") }
        if !guarded && let Some(p) = after("import") { r.imports.push(p); r.lines.push(n) }
        guarded = l.starts_with("@if(") && !l.contains("import");      // an optional import: compiles without the module
    }
    let (b, mut toks, mut i, mut line) = (code.as_bytes(), vec![], 0, 1);
    while i < b.len() {
        let s = i;
        if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1 }
            toks.push((&code[s..i], line));
        } else { if b"{}@".contains(&b[i]) { toks.push((&code[i..=i], line)) } else if b[i] == b'\n' { line += 1 } i += 1 }
    }
    let word = |t: &str| !b"{}@".contains(&t.as_bytes()[0]);
    let from = |t: &str| &code[t.as_ptr() as usize - code.as_ptr() as usize..];     // the code from a token on
    // method: the next func wraps, replaces or adds a method; unless: the next definition is under @if(!ModuleExists(..))
    let (mut depth, mut method, mut hook, mut add, mut unless) = (0usize, false, None, None, false);
    for (k, &(t, at)) in toks.iter().enumerate() {
        let next = toks.get(k + 1).map(|n| n.0).filter(|n| word(n));
        match t {
            "{" => depth += 1,
            "}" => depth = depth.saturating_sub(1),
            "@" => {
                method |= next.is_some_and(|a| ["Method", "Global", "Constructor", "Field"].into_iter().any(|s| a.ends_with(s)));
                unless |= next == Some("if") && from(toks[k + 1].0)[2..].trim_start_matches([' ', '(']).starts_with('!');
                let class = || toks.get(k + 2).map(|n| n.0).filter(|n| word(n) && !["public", "private", "protected", "func", "cb", "final", "static"].contains(n));
                hook = match next {
                    Some("replaceMethod" | "replaceGlobal") => Some((Hook::Replace, class(), at)),
                    Some("wrapMethod" | "wrapGlobal") => Some((Hook::Shadow, class(), at)),    // a Wrap once its body calls wrappedMethod()
                    Some("wrapConstructor") => Some((Hook::Wrap, class(), at)),
                    Some(a @ ("addMethod" | "addField")) => { add = class().map(|c| (c, a == "addField", at)); None }    // adds its own: no hook on the game's
                    _ => hook,
                };
            }
            "class" | "struct" | "enum" => if !std::mem::take(&mut unless) { r.defs.extend(next.map(str::to_string)) },
            "func" | "let" | "var" if depth == 0 => {
                let (a, guarded) = (add.take(), std::mem::take(&mut unless));
                if let (Some((h, c, at)), Some(n), false) = (hook.take(), next, guarded) {
                    let h = if h == Hook::Shadow && calls(&toks[k..]) { Hook::Wrap } else { h };
                    r.hooks.push((h, c.map_or_else(|| n.to_string(), |c| format!("{c}.{n}")), at));
                }
                if let (Some((c, field, at)), Some(n), false) = (a, next, guarded) {
                    r.adds.push((if field { format!("{c}.{n}") } else { format!("{c}.{n}{}", params(from(n))) }, at));
                }
                let native = toks[k.saturating_sub(3)..k].iter().any(|p| p.0 == "native" || p.0 == "importonly");   // declares the game's own
                if t == "func" && !method && !native && !guarded { r.defs.extend(next.map(|n| format!("{n}{}", params(from(n))))) }
                method = false;
            }
            "func" | "let" | "var" | "import" => unless = false,
            _ => {}
        }
    }
    r.names = toks.into_iter().map(|t| t.0).filter(|t| word(t)).map(str::to_string).collect();
    r
}

/// Calls `f` with every file under `d`, at most 8 folders deep. Links aren't followed.
pub fn walk(d: &Path, depth: u8, f: &mut dyn FnMut(PathBuf)) {
    for e in fs::read_dir(d).into_iter().flatten().flatten() {
        match e.file_type() { Ok(t) if t.is_dir() && depth < 8 => walk(&e.path(), depth + 1, f), Ok(t) if t.is_file() => f(e.path()), _ => {} }
    }
}

/// Every redscript file in each root: in r6/scripts, and in RED4ext plugin folders, which hold scripts too (Codeware's).
pub fn scripts(roots: &[&Path]) -> Vec<Script> {
    let (mut v, mut seen) = (vec![], HashSet::new());
    for (root, r) in roots.iter().enumerate() {
        for d in ["r6/scripts", "red4ext/plugins"].into_iter().filter_map(|d| resolve(r, d)) {
            walk(&d, 0, &mut |p: PathBuf| {
                if !ext(&p, &["reds"]) { return }
                let Ok(file) = p.strip_prefix(r).map(|x| x.to_string_lossy().replace('\\', "/")) else { return };
                let Some(entry) = unit(&file).filter(|_| seen.insert(file.to_lowercase())) else { return };     // the first root (highest MO2 priority) wins
                v.push(Script { root, unit: entry, file, r: reds(&String::from_utf8_lossy(&read(&p, 8 << 20).unwrap_or_default())) });
            });
        }
    }
    v
}

/// A definition's name without a function's parameter types: "Helper(Int32)" -> "Helper".
fn bare(d: &str) -> &str { d.split('(').next().unwrap_or(d) }

/// The add-ons that build on the entries in `gone` (root, entry), and then on those, each with the entry it builds on:
/// entries whose scripts import a module only `gone` declares, or use a class or function `gone` defines in a module
/// they import or add to. Left behind, redscript can't compile them, and that stops every script mod.
fn addons(idx: &[Script], mut gone: Vec<(usize, String)>) -> Vec<(usize, String, String)> {
    let mut decl: BTreeMap<&str, Vec<&Script>> = BTreeMap::new();
    for s in idx { if let Some(m) = &s.module { decl.entry(m).or_default().push(s) } }
    fn module<'a>(decl: &BTreeMap<&str, Vec<&Script>>, p: &'a str) -> Option<&'a str> {    // "A.B.Thing" -> "A.B", if A.B is declared
        let mut q = p;
        loop { if decl.contains_key(q) { return Some(q) } q = &q[..q.rfind('.')?] }
    }
    let mut found = vec![];
    loop {
        let out = |s: &Script| gone.iter().any(|(r, u)| *r == s.root && *u == s.unit);
        let mut new: Vec<(usize, String, String)> = vec![];
        for s in idx.iter().filter(|s| !out(s)) {
            if new.iter().any(|(r, u, _)| *r == s.root && *u == s.unit) { continue }
            let base = s.imports.iter().filter_map(|p| module(&decl, p)).map(|m| (m, true)).chain(s.module.as_deref().map(|m| (m, false))).find_map(|(m, imported)| {
                let theirs: Vec<&Script> = decl[m].iter().copied().filter(|o| out(o)).collect();
                let all = imported && theirs.len() == decl[m].len();
                theirs.into_iter().find(|o| all || o.defs.iter().map(|d| bare(d)).any(|d| s.names.contains(d) && !s.defs.iter().any(|x| bare(x) == d))).map(|o| o.unit.clone())
            });
            if let Some(b) = base { new.push((s.root, s.unit.clone(), b)) }
        }
        if new.is_empty() { return found }
        gone.extend(new.iter().map(|(r, u, _)| (*r, u.clone())));
        found.extend(new);
    }
}

/// Script mods in r6/scripts that import a module no installed script declares (outside `@if(ModuleExists(..))`), as
/// (root, entry, modules): redscript won't compile them at the next launch, and that stops every script mod.
fn unresolved(idx: &[Script]) -> Vec<(usize, String, Vec<String>)> {
    let decl: HashSet<&str> = idx.iter().filter_map(|s| s.module.as_deref()).collect();
    let mut out: Vec<(usize, String, Vec<String>)> = vec![];
    for s in idx.iter().filter(|s| s.unit.to_ascii_lowercase().starts_with("r6/scripts/")) {
        for p in s.imports.iter().filter_map(|p| unmet(&decl, p)) {
            match out.iter_mut().find(|o| o.0 == s.root && o.1 == s.unit) {
                Some(o) => if !o.2.contains(&p) { o.2.push(p) },
                None => out.push((s.root, s.unit.clone(), vec![p])),
            }
        }
    }
    for o in &mut out { let all = o.2.clone(); o.2.retain(|m| !all.iter().any(|a| under(m, a))); o.2.sort() }   // "A.B" goes without saying after "A"
    out
}

fn under(a: &str, b: &str) -> bool { a.strip_prefix(b).is_some_and(|t| t.starts_with('.')) }     // "A.B" is under "A"

/// The module an import needs when nothing in `decl` provides it. A version marker ("X.Api4_9_14") must be declared
/// itself, since an older copy of the core declares X too; any other import is met by its module or one above or below.
pub fn unmet(decl: &HashSet<&str>, p: &str) -> Option<String> {
    let mark = p.match_indices('.').map(|(i, _)| &p[..i]).chain([p]).find(|q| crate::net::marker(q).is_some());
    let met = match mark { Some(q) => decl.iter().any(|m| *m == q || under(m, q)), None => decl.iter().any(|m| *m == p || under(p, m) || under(m, p)) };
    (!p.is_empty() && !met).then(|| mark.unwrap_or(p).to_string())
}

/// The RED4ext plugin or redscript mod folder a path points into: "red4ext/plugins/ArchiveXL/ArchiveXL.dll" -> "red4ext/plugins/archivexl".
fn mod_folder(d: &str) -> Option<String> {
    let s: Vec<String> = d.split(['/', '\\']).take(3).map(str::to_lowercase).collect();
    matches!(s.as_slice(), [a, b, _] if (a == "red4ext" && b == "plugins") || (a == "r6" && b == "scripts")).then(|| s.join("/"))
}

/// A loader DLL a mod puts beside the game exe, such as RED4ext's: "bin/x64/winmm.dll" -> "winmm". Wine loads its own
/// DLL of that name instead, unless told otherwise.
fn loader(p: &str) -> Option<String> { p.replace('\\', "/").to_lowercase().strip_prefix("bin/x64/")?.strip_suffix(".dll").filter(|f| !f.contains('/')).map(str::to_string) }

/// The newest time a folder or any file directly in it was modified or created. Logs don't count: mods write those as they run.
fn changed(p: &Path) -> Option<SystemTime> {
    let t = |m: fs::Metadata| [m.modified().ok(), m.created().ok()].into_iter().flatten().max();
    let own = files(p).filter(|f| !name(f).to_lowercase().contains(".log"));
    fs::metadata(p).ok().and_then(t).into_iter().chain(own.filter_map(|f| fs::metadata(f).ok()).filter_map(t)).max()
}

/// "red4ext-2026-11-04-03-19-14.log" -> ("red4ext", "20261104031914"): a log named `<who>-<date>-<time>.log`.
fn log_name(file: &str) -> Option<(&str, String)> {
    let s = file.strip_suffix(".log")?;
    let cut = s.len().checked_sub(20)?;
    let (who, ts) = (s.get(..cut)?, s.get(cut..)?.strip_prefix('-')?);
    let d: String = ts.chars().filter(char::is_ascii_digit).collect();
    (d.len() == 14 && ts.len() == 19 && !who.is_empty()).then_some((who, d))
}

/// "[ERROR - Wed, 4 Nov 2026 03:28:29 -0500] ..." -> "20261104032829", the local time a redscript log line was written.
fn redscript_stamp(l: &str) -> Option<String> {
    let w: Vec<&str> = l.strip_prefix('[')?.split(']').next()?.split(" - ").nth(1)?.split_whitespace().collect();
    let month = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|m| w.get(2).is_some_and(|x| x.eq_ignore_ascii_case(m)))? + 1;
    let time: String = w.get(4)?.chars().filter(char::is_ascii_digit).collect();
    Some(format!("{}{month:02}{:02}{time}", w.get(3)?, w.get(1)?.parse::<u32>().ok()?)).filter(|s| s.len() == 14)
}

/// "20261104031914" -> "2026-11-04 03:19"
fn when(d: &str) -> String { format!("{}-{}-{} {}:{}", &d[..4], &d[4..6], &d[6..8], &d[8..10], &d[10..12]) }

/// An error line of a spdlog-style mod log, "[time] [error] [thread] [Who] message", as (who, message).
fn error_line(l: &str) -> Option<(Option<&str>, &str)> {
    let (mut rest, mut error, mut who) = (l.trim_start(), false, None);
    while who.is_none() && let Some(r) = rest.strip_prefix('[') {
        let (tag, after) = r.split_once(']')?;
        let t = tag.trim();
        match t.to_ascii_lowercase().as_str() {
            "error" | "err" | "critical" | "fatal" => error = true,
            "info" | "warning" | "warn" | "debug" | "trace" => return None,
            _ if t.starts_with(|c: char| c.is_ascii_digit()) => {}   // time or thread id
            _ => who = Some(t),
        }
        rest = after.trim_start();
    }
    (error && !rest.is_empty()).then_some((who, rest))
}

/// A mod the game won't run: a plugin RED4ext refused or one built for another game runtime, a script mod redscript
/// couldn't compile, world edits ArchiveXL skipped, a script RED4ext closed the game over, a file a mod's log says is
/// in its way, or a mod whose code Advanced Crash Reporter caught running when the game crashed. `folder` is its entry, lowercase, such as "red4ext/plugins/archivexl". With `near`, Remove offers only
/// same-named entries beside it (a file left from an older version and its .xl), never the mod's parts elsewhere.
#[derive(Clone, Debug)]
pub struct Refused { pub folder: String, pub name: String, pub version: Option<String>, pub why: String, pub near: bool }

/// What the logs say about the last launch, read only when that launch ran this game exe.
#[derive(Debug, Default)]
pub struct Last {
    pub when: String,                         // local time from the log's name, e.g. "2026-11-04 03:19"
    pub refused: Vec<Refused>,                // plugins RED4ext refused to load
    pub errors: Vec<(String, String)>,        // (who, message) from the mods' own logs
    pub crash: Option<(String, String)>,      // (what Advanced Crash Reporter concluded, its report)
    pub report: Option<PathBuf>,              // that report, for Open report
    pub memory: Option<String>,               // memory was nearly full when the game crashed or closed
    pub lead: Option<String>,                 // the mods named after a character the crash report names, such as a redesign
}

fn older(r: &str, exe: &str) -> &'static str { if cmp_ver(r, exe).is_lt() { "an older" } else { "a newer" } }

pub fn count(n: usize, noun: &str) -> String { format!("{n} {noun}{}", if n == 1 { "" } else { "s" }) }

/// "a", "a and b", "a, b and c"
pub fn list(v: &[String]) -> String { match v { [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")), _ => v.concat() } }

/// One redscript error: (code, file, message), such as ("UNRESOLVED_IMPORT", "a.reds", "module 'X' has no members or does not exist").
type Fault<'a> = (&'a str, &'a str, &'a str);

/// Why redscript couldn't compile a mod (its folder in r6/scripts), from its errors. Mods it builds on that aren't
/// installed, a name defined twice (by a copy of itself, another mod or the game) and names nothing defines each have
/// their own fix; anything else points to a game update.
fn cause(folder: &str, errs: &[Fault]) -> String {
    let (mut imports, mut names): (Vec<String>, Vec<(String, usize)>) = (vec![], vec![]);
    for (code, _, m) in errs {
        let Some(n) = m.split('\'').nth(1).filter(|n| !n.is_empty()).map(str::to_string) else { continue };
        match *code {
            "UNRESOLVED_IMPORT" => if !imports.contains(&n) { imports.push(n) },
            "UNRESOLVED_REF" | "UNRESOLVED_TYPE" | "UNRESOLVED_FN" => match names.iter_mut().find(|x| x.0 == n) { Some(x) => x.1 += 1, None => names.push((n, 1)) },
            _ => {}
        }
    }
    let mods: Vec<String> = imports.iter().filter(|m| !imports.iter().any(|o| m.starts_with(&format!("{o}.")))).cloned().collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.1));               // the most used first: the best hint at what's missing
    let twice = errs.iter().find(|e| e.0 == "SYM_REDEFINITION").map(|&(_, f, m)| {
        // the other definition's path: its file, and its mod folder (the part after "scripts", a file for a loose script)
        let bits: Vec<&str> = m.split("defined at '").nth(1).unwrap_or("").split(['/', '\\']).collect();
        let file = bits.last().and_then(|b| b.split(':').next()).filter(|b| !b.is_empty());
        let other = bits.iter().rposition(|b| b.eq_ignore_ascii_case("scripts")).and_then(|i| bits.get(i + 1)).and_then(|o| o.split(':').next());
        let path = || bits.iter().rposition(|b| ["r6", "red4ext"].iter().any(|r| b.eq_ignore_ascii_case(r))).map(|i| bits[i..bits.len() - 1].iter().copied().chain(file).collect::<Vec<_>>().join("/"));
        match (file, other) {
            (Some(o), Some(d)) if d.eq_ignore_ascii_case(folder) => format!("Part of it is installed twice ({f} repeats {o}): delete the extra copy."),
            (Some(o), Some(_)) if o.eq_ignore_ascii_case(f) => format!("Part of it is installed twice ({f} repeats {}): delete the extra copy.", path().unwrap_or_else(|| o.into())),
            (Some(o), Some(d)) => format!("It and {} both define the same name ({f}; {o}), so they can't be installed together: keep one of them.", d.trim_end_matches(".reds")),
            _ if m.contains("pre-compiled") => format!("It defines a type the game's own scripts already have ({f}): it likely needs an update for this game version."),
            _ => format!("It defines a name something else installed defines too ({f}): remove the extra copy, or the other mod that defines it."),
        }
    });
    if !mods.is_empty() { format!("It builds on {}, which no installed mod provides: install or put back the mod that does, or remove this one too.", list(&mods)) }
    else if let Some(t) = twice { t }
    else if !names.is_empty() {
        let top: Vec<String> = names.iter().take(3).map(|n| n.0.clone()).collect();
        format!("It uses {} that nothing installed defines, such as {}: a mod it needs is missing, another mod replaced its files, or it needs an update for this game version.",
                count(names.len(), "name"), list(&top))
    }
    else { format!("{} such as \"{}\": it likely needs an update for this game version.", count(errs.len(), "error"), errs.first().map_or("", |e| e.2)) }
}

/// Does a mod's log line say a file is in its way, such as an older copy an update left behind?
/// ("Conflicting older X component: <path>", "X 1.x is still installed (<path>). Delete it")
fn in_the_way(msg: &str) -> bool {
    let w: Vec<String> = msg.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty()).map(str::to_string).collect();
    w.iter().any(|x| x.starts_with("conflict") || ["older", "leftover", "outdated", "obsolete", "duplicate"].contains(&x.as_str()))
        || w.windows(2).any(|p| matches!([p[0].as_str(), p[1].as_str()], ["still", "installed"] | ["left", "over"] | ["delete" | "remove", "it"]))
}

/// The installed file or folder in a mod folder that a log line names, from its root: "(F:\...\Cyberpunk 2077\archive\pc\mod\X.archive).
/// Delete it" -> "archive/pc/mod/X.archive". A path can hold spaces, so trailing words are dropped until one resolves.
fn named(roots: &[&Path], msg: &str) -> Option<String> {
    let m = msg.replace('\\', "/");
    let low = m.to_ascii_lowercase();                         // same byte offsets
    let starts: Vec<usize> = MOD_DIRS.iter().chain(&["bin/x64/plugins"]).flat_map(|d| low.match_indices(&format!("{d}/")).map(|(i, _)| i).collect::<Vec<_>>())
        .filter(|&i| i == 0 || !low.as_bytes()[i - 1].is_ascii_alphanumeric()).collect();
    starts.into_iter().find_map(|i| {
        let rest = &m[i..];
        let mut p = &rest[..rest.find(['"', '\'', '(', ')', '[', ']', ',', ';', '<', '>', '|', '*']).unwrap_or(rest.len())];
        loop {
            p = p.trim_end_matches(['.', ':', ' ']);
            if unit(p).is_some() && roots.iter().any(|r| resolve(r, p).is_some()) { return Some(p.to_string()) }
            p = &p[..p.rfind(' ')?];
        }
    })
}

/// Files named `file` in RED4ext plugin folders, such as a copy left there by an older version of a mod that now installs to archive/pc/mod.
fn copies(roots: &[&Path], file: &str) -> Vec<String> {
    let mut v = vec![];
    for r in roots {
        let Some(d) = resolve(r, "red4ext/plugins") else { continue };
        walk(&d, 0, &mut |p: PathBuf| if name(&p).eq_ignore_ascii_case(file) && let Ok(x) = p.strip_prefix(r) { v.push(x.to_string_lossy().replace('\\', "/")) });
    }
    v
}

/// Has the mod in `folder` been removed or changed since `at`, when a log reported it?
fn gone(roots: &[&Path], folder: &str, at: SystemTime) -> bool {
    roots.iter().find_map(|r| resolve(r, folder)).and_then(|p| changed(&p)).is_none_or(|t| t > at)
}

/// RED4ext's newest log (and redscript's, the mod logs and the crash report from the same launch), if that launch ran `exe`.
/// `framework` tells a framework's mod entry, which a log can't make a leftover.
fn last_launch(roots: &[&Path], exe: &str, framework: &dyn Fn(&str) -> bool, entries: &[Vec<String>]) -> Option<Last> {
    let logs: Vec<PathBuf> = roots.iter().filter_map(|r| resolve(r, "red4ext/logs")).flat_map(|d| files(&d)).collect();
    let r4 = logs.iter().filter_map(|p| log_name(&name(p)).filter(|(w, _)| w.eq_ignore_ascii_case("red4ext")).map(|(_, d)| (p, d)))
        .max_by(|a, b| a.1.cmp(&b.1)).and_then(|(log, stamp)| {
            let text = String::from_utf8_lossy(&read(log, 16 << 20)?).into_owned();
            text.lines().any(|l| l.split("File version: ").nth(1).is_some_and(|v| v.trim() == exe)).then(|| (log.clone(), stamp, text))
        });
    // without RED4ext, Advanced Crash Reporter's own log tells when the last launch started
    let (log, stamp, text) = r4.or_else(|| Some((PathBuf::new(), acr_launch(roots, exe)?, String::new())))?;
    let at = fs::metadata(&log).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut last = Last { when: when(&stamp), ..Default::default() };

    let mut folder = String::new();
    for l in text.lines() {
        if let Some(p) = l.split("Loading plugin from '").nth(1) {
            let bits: Vec<&str> = p.split(['/', '\\']).collect();
            folder = bits.iter().rposition(|b| b.eq_ignore_ascii_case("plugins")).and_then(|i| bits.get(i + 1))
                .map_or(String::new(), |f| format!("red4ext/plugins/{}", f.trim_end_matches("'...").to_lowercase()));
        } else if let Some((who, tail)) = l.split("[RED4ext] ").nth(1).and_then(|r| r.split_once(" is incompatible with the current patch"))
            && let Some((name, version)) = who.rsplit_once(" (version: ") {
            let runtime = tail.split("runtime of the plugin is ").nth(1).map_or("", str::trim);
            if !folder.is_empty() && !gone(roots, &folder, at) {
                last.refused.push(Refused { folder: folder.clone(), name: name.to_string(), version: Some(version.trim_end_matches(')').to_string()),
                    why: format!("RED4ext refused to load it at your last launch ({}): it's built for {} game version.", last.when, older(runtime, exe)), near: false });
            }
        }
    }

    let rs = roots.iter().find_map(|r| resolve(r, "r6/logs/redscript_rCURRENT.log"));
    if let Some(rs) = rs && let Some(b) = read(&rs, 16 << 20) && let Ok(at) = fs::metadata(&rs).and_then(|m| m.modified()) {
        let t = String::from_utf8_lossy(&b);
        if t.lines().rev().find_map(redscript_stamp).is_some_and(|d| d >= stamp) {
            let lines: Vec<&str> = t.lines().collect();
            let mut failed: Vec<(String, String, Vec<Fault>)> = vec![];      // (folder, name, errors)
            for (i, l) in lines.iter().enumerate().filter(|(_, l)| l.starts_with("[ERROR")) {
                let Some(path) = l.split(" At ").nth(1) else { continue };
                let bits: Vec<&str> = path.split(['/', '\\']).collect();
                let Some(f) = bits.iter().rposition(|b| b.eq_ignore_ascii_case("scripts")).and_then(|i| bits.get(i + 1)).filter(|f| !f.contains(".reds")) else { continue };
                let code = l.split("] [").nth(1).and_then(|c| c.split(']').next()).unwrap_or("");
                let file = bits.last().and_then(|b| b.split(':').next()).unwrap_or("");
                let msg = lines.get(i + 3).filter(|_| lines.get(i + 2).is_some_and(|c| c.trim_start().starts_with('^'))).map_or("", |m| m.trim());
                match failed.iter_mut().find(|x| x.1 == *f) { Some(x) => x.2.push((code, file, msg)), None => failed.push((format!("r6/scripts/{}", f.to_lowercase()), f.to_string(), vec![(code, file, msg)])) }
            }
            failed.retain(|x| !gone(roots, &x.0, at));
            if !failed.is_empty() {
                last.errors.push(("redscript".into(), format!("Couldn't compile {}, so no script mod ran.", count(failed.len(), "mod"))));
            }
            for (folder, name, errs) in failed {
                let why = format!("redscript couldn't compile it at your last launch ({}), which stops every script mod. {}", last.when, cause(&name, &errs));
                last.refused.push(Refused { folder, name, version: None, near: false, why });
            }
        }
    }

    let plugin_logs = roots.iter().filter_map(|r| resolve(r, "red4ext/plugins")).flat_map(|d| files(&d)).filter(|d| d.is_dir()).flat_map(|d| files(&d));
    let mut sources: Vec<PathBuf> = logs.iter().cloned().chain(plugin_logs).collect();
    sources.sort_by_cached_key(|p| (log_name(&name(p)).is_none_or(|(w, _)| !w.eq_ignore_ascii_case("red4ext")), p.clone()));   // RED4ext's own first
    let mut per: BTreeMap<String, (usize, String)> = BTreeMap::new();   // log owner -> (errors, name as shown)
    let mut stale: Vec<(String, Vec<String>, SystemTime)> = vec![];     // ArchiveXL world edits whose target has changed: (.xl, mismatches, log time)
    let mut leftovers: Vec<(String, String, String, SystemTime)> = vec![];   // files a mod's log says are in its way: (path, who, message, log time)
    let mut invalid: Vec<(String, usize, String, SystemTime)> = vec![];     // scripts RED4ext closed the game over: (path, errors, first, log time)
    let mut oom = false;                                                     // the game's crash report says it ran out of memory
    for p in sources {
        let Some((owner, d)) = log_name(&name(&p)).map(|(w, d)| (w.to_string(), d)) else { continue };
        if d < stamp { continue }
        let Some(b) = read(&p, 16 << 20) else { continue };
        let at = fs::metadata(&p).and_then(|m| m.modified()).unwrap_or_else(|_| SystemTime::now());
        for l in String::from_utf8_lossy(&b).lines() {
            let Some((tag, msg)) = error_line(l) else { continue };
            // "X.xl: The target node #15 has type A, but the mod expects B." (or "The target sector has N node(s), ...")
            if let Some((xl, what)) = msg.split_once(": The target ").filter(|(x, w)| x.to_ascii_lowercase().ends_with(".xl") && w.contains("but the mod expects")) {
                match stale.iter_mut().find(|s| s.0 == xl) { Some(s) => if !s.1.iter().any(|w| w == what) { s.1.push(what.into()) }, None => stale.push((xl.into(), vec![what.into()], at)) }
                continue
            }
            // RED4ext copies the game's own crash report into its log, one error line per field: keep only its message
            if msg.trim_matches(['-', '=', ' ']).is_empty() || ["Crash report", "File:", "Line:", "Condition:"].iter().any(|s| msg.starts_with(s)) { continue }
            let msg = msg.strip_prefix("Message: ").map_or_else(|| msg.to_string(), |m| format!("The game's crash report says: {m}"));
            let (who, msg) = match tag {                                  // a log is its owner's, whatever part of it wrote the line
                Some(t) if t.eq_ignore_ascii_case(&owner) => (t.to_string(), msg),
                Some(t) => (owner.clone(), format!("[{t}] {msg}")),
                None => (owner.clone(), msg),
            };
            oom |= who == "RED4ext" && msg.starts_with("The game's crash report says: ") && msg.to_ascii_lowercase().contains("out of memory");
            // "Script validation error: Missing native global function 'X.Y' at <path>:3": a script needs native code no plugin provides
            if who == "RED4ext" && let Some((what, at_path)) = msg.strip_prefix("Script validation error: ").and_then(|m| m.rsplit_once(" at "))
                && let Some(p) = named(roots, at_path.trim_end_matches(|c: char| c.is_ascii_digit() || c == ':')) {
                match invalid.iter_mut().find(|x| x.0 == p) { Some(x) => x.1 += 1, None => invalid.push((p, 1, what.to_string(), at)) }
                continue
            }
            if in_the_way(&msg) && let Some(p) = named(roots, &msg).filter(|p| !unit(p).is_some_and(|u| framework(&u))) {
                if !leftovers.iter().any(|x| x.0 == p) { leftovers.push((p, who, msg, at)) }
                continue
            }
            let n = per.entry(who.to_lowercase()).or_insert_with(|| (0, who.clone()));
            n.0 += 1;
            if n.0 <= 3 && last.errors.len() < 30 && !last.errors.iter().any(|(w, m)| *w == who && *m == msg) { last.errors.push((who, msg)) }
        }
    }
    for (n, who) in per.into_values().filter(|(n, _)| *n > 3) { last.errors.push((who, format!("...and {} more in its log.", n - 3))) }
    for (xl, what, at) in stale {
        let rel = format!("archive/pc/mod/{xl}");
        let found = roots.iter().any(|r| resolve(r, &rel).is_some());
        if found && !gone(roots, &rel, at) {
            let others = copies(roots, &xl);
            let also = if others.is_empty() { String::new() } else { format!(
                " Another copy is in {}: if it's left from an older version, move it out by hand first and launch again, as it may be the one that no longer fits.", list(&others)) };
            last.refused.push(Refused { folder: rel.to_lowercase(), name: xl.split('.').next().unwrap_or(&xl).to_string(), version: None, near: false, why: format!(
                "At your last launch ({}), ArchiveXL skipped its world edits in {}: the map has changed since it was made, in a game update or an update of \
                 the mod whose area it edits. Edits that still seemed to fit may change the wrong objects, which can crash the game where they load. It needs an update.{also}",
                last.when, count(what.len(), "place")) });
        } else if !found { last.errors.push(("ArchiveXL".into(), format!("{xl}'s world edits no longer fit the map in {}.", count(what.len(), "place")))) }
    }

    let mut closed = vec![];
    for (p, n, what, _) in invalid.into_iter().filter(|x| !gone(roots, &x.0, x.3)) {
        let (entry, file) = (unit(&p).unwrap_or_default(), p.rsplit('/').next().unwrap_or(&p));
        let name = entry.rsplit('/').next().unwrap_or(&entry).to_string();
        let more = if n > 1 { format!(" and {} more", n - 1) } else { String::new() };
        let how = if entry == p { "No loaded plugin provides it, so it's likely left from an older version of a plugin: back it up and remove it." }
            else { "The plugin it needs is missing, didn't load, or is another version: update or reinstall the mod, or back it up and remove it." };
        closed.push(name.clone());
        last.refused.push(Refused { folder: entry.to_lowercase(), name, version: None, near: entry == p,
            why: format!("At your last launch ({}), RED4ext closed the game over {file}: \"{what}\"{more}. {how}", last.when) });
    }
    if !closed.is_empty() {
        last.errors.insert(0, ("RED4ext".into(), format!("Closed the game at startup: {} need{} native code that no loaded plugin provides.", list(&closed), if closed.len() == 1 { "s" } else { "" })));
    }
    for (p, who, msg, _) in leftovers.into_iter().filter(|x| !gone(roots, &x.0, x.3)) {
        let (entry, file) = (unit(&p).unwrap_or_default(), p.rsplit('/').next().unwrap_or(&p));
        let owner = entry.rsplit('/').next().unwrap_or(&entry);
        let (name, how) = if entry == p { (file.to_string(), "If it's left from an older version, back it up and remove it.".to_string()) } else { (format!("{file} (in {owner})"), format!(
            "It's in {owner}'s folder, and Back up and remove only takes whole mods: if it's left from an older version, move {p} out by hand and keep a copy.")) };
        last.refused.push(Refused { folder: p.to_lowercase(), name, version: None, near: true, why: format!("{who}'s log at your last launch ({}): \"{msg}\" {how}", last.when) });
    }

    let reports = reports_dir(roots);
    let mut found: Vec<(String, PathBuf)> = reports.iter().flat_map(|d| files(d)).filter_map(|p| {
        let n = name(&p);
        let d: String = n.get(..15)?.chars().filter(char::is_ascii_digit).collect();
        (n.ends_with(".txt") && d.len() == 14 && d >= stamp).then_some((d, p))
    }).collect();
    found.sort();
    let (mut mem, mut did) = (None, "");                                    // memory when the game crashed or closed, and which it did
    for (_, p) in found.iter().rev() {
        let Some(b) = read(p, 4 << 20) else { continue };
        let t = String::from_utf8_lossy(&b);
        let hang = name(p).contains("-hang-");
        // a "freeze" while a message box waits for the player, such as redscript's error box, is no freeze
        if hang && t.lines().skip_while(|l| !l.starts_with("# PRIMARY STACK")).take(16).any(|l| l.contains("MessageBox")) { continue }
        if field(&t, "Game version").is_some_and(|v| v.contains(exe)) && let Some(v) = field(&t, "Verdict").or_else(|| field(&t, "Summary")) {
            let rel = roots.iter().find_map(|r| p.strip_prefix(r).ok()).unwrap_or(p).display().to_string();
            let hooks = call_path_hooks(&t);
            let also = if hooks.is_empty() { String::new() } else { format!(" Also hooked in on the call path: {}.", hooks.join(", ")) };
            (did, mem) = (if hang { "froze" } else { "crashed" }, memory(&t));
            let (v, nums) = (v.trim_end_matches('.'), mem.as_ref().map_or(String::new(), |(c, g, _)| format!(" ({c} committed, {g} of it by the game)")));
            // a crash when memory ran out isn't a mod's fault, whatever the verdict says
            last.crash = Some((if oom { format!("Your last launch {did} because the game ran out of memory{nums}: {FREE}. Advanced Crash Reporter's verdict ({v}) likely doesn't apply.") }
                               else { format!("Your last launch {did}. Advanced Crash Reporter's verdict: {v}.{also}") }, rel));
            last.report = Some(p.clone());
            if !oom { last.lead = named_after(&t, roots, entries, framework) }
            // the mod whose own code was running: unless it's a framework, or changed since
            if !oom && let Some((u, version, strength)) = culprit(&t, roots, framework)
                && let Ok(at) = fs::metadata(p).and_then(|m| m.modified()) && !gone(roots, &u, at) {
                last.refused.push(Refused { folder: u.to_lowercase(), name: u.rsplit('/').next().unwrap_or(&u).to_string(), version, near: false, why: format!(
                    "{strength} culprit of your last launch's {} ({}), says Advanced Crash Reporter: its own code was running then. Update it, or back it up and remove it.",
                    if hang { "freeze" } else { "crash" }, last.when) });
            }
        }
        break;
    }
    if oom && last.crash.is_none() {
        let rel = roots.iter().find_map(|r| log.strip_prefix(r).ok()).unwrap_or(&log).display().to_string();
        last.crash = Some((format!("Your last launch crashed because the game ran out of memory: {FREE}."), rel));
    }
    // no crash: the crash reporter's newest routine snapshot of this launch, from a few seconds before the game closed
    if did.is_empty() && let Some(p) = reports.and_then(|d| files(&d.join("watch")).max_by_key(|p| (changed(p), name(p)))) && let Some(b) = read(&p, 4 << 20) {
        let t = String::from_utf8_lossy(&b);
        let at: String = field(&t, "Generated").unwrap_or("").chars().filter(char::is_ascii_digit).take(14).collect();
        if field(&t, "Game version").is_some_and(|v| v.contains(exe)) && at.len() == 14 && at >= stamp { mem = memory(&t) }
    }
    if !oom && let Some((c, g, true)) = &mem {
        let at = if did.is_empty() { "just before the game closed".to_string() } else { format!("when it {did}") };
        last.memory = Some(format!("Memory was nearly full {at} ({c} committed, {g} of it by the game), and running out can crash the game or cut its sound: {FREE}."));
    }
    Some(last)
}

/// Where Advanced Crash Reporter writes its reports: the `output_dir` its config.ini sets (relative to its folder), or
/// the reports folder beside it.
fn reports_dir(roots: &[&Path]) -> Option<PathBuf> {
    let acr = roots.iter().find_map(|r| resolve(r, "bin/x64/plugins/AdvancedCrashReporter"))?;
    let ini = read(&acr.join("config.ini"), 1 << 16).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let set = ini.lines().find_map(|l| l.trim().strip_prefix("output_dir")?.trim_start().strip_prefix('=').map(|v| v.trim().trim_matches('"').to_string()));
    set.filter(|v| !v.is_empty()).map(|v| acr.join(v)).filter(|d| d.is_dir()).or_else(|| resolve(&acr, "reports"))
}

/// When the last launch started ("20261104181648"), from the first line of Advanced Crash Reporter's own log, if that
/// launch ran `exe` ("module #000 loaded: Cyberpunk2077.exe [GAME-EXE] gap=0.000s v3.0.88.46235").
fn acr_launch(roots: &[&Path], exe: &str) -> Option<String> {
    let b = read(&roots.iter().find_map(|r| resolve(r, "bin/x64/plugins/AdvancedCrashReporter/AdvancedCrashReporter.log"))?, 16 << 20)?;
    let t = String::from_utf8_lossy(&b);
    let d: String = t.get(1..20)?.chars().filter(char::is_ascii_digit).collect();
    (d.len() == 14 && t.lines().take(50).any(|l| l.contains("loaded: Cyberpunk2077.exe") && l.trim_end().ends_with(&format!(" v{exe}")))).then_some(d)
}

/// The mod entry Advanced Crash Reporter calls the strong or likely culprit, when its own code was running (MOD
/// INVOLVEMENT's "RUNNING" blocks, each mod followed by `in <its folder>`), with its version and "Strong" or "Likely".
/// Never a framework: crashes often only pass through one, so the verdict line covers those.
fn culprit(report: &str, roots: &[&Path], framework: &dyn Fn(&str) -> bool) -> Option<(String, Option<String>, String)> {
    let (strength, who) = field(report, "Verdict")?.split_once(" culprit: ").filter(|(s, _)| ["Strong", "Likely"].contains(s))?;
    let (mut running, mut module) = (false, "");
    for l in report.lines().skip_while(|l| !l.starts_with("# MOD INVOLVEMENT")).skip(1).take_while(|l| !l.starts_with("# ")) {
        if !l.starts_with(' ') { running = l.contains(" RUNNING "); continue }
        let t = l.trim();
        if !running || t.starts_with("->") { continue }
        // a module's own line, "BlurBegoneNative.dll  [MOD-RED4EXT ] frame #32", then its folder: "RED4ext plugin "BlurBegoneNative" 2.6.0 by CyanideX, in red4ext/plugins/BlurBegone"
        let path = match t.split_once(' ').map(|(m, r)| (m, r.trim_start())).filter(|(_, r)| r.starts_with('[')) {
            Some((m, r)) => { module = m; if r.starts_with("[MOD") && m.to_ascii_lowercase().ends_with(".asi") { format!("bin/x64/plugins/{m}") } else { continue } }
            None => t.to_string(),
        };
        let Some(u) = named(roots, &path).and_then(|p| unit(&p)) else { continue };
        let stem = module.rsplit_once('.').map_or(module, |m| m.0);
        if (key(&u) == key(who) || stem.eq_ignore_ascii_case(who)) && !framework(&u) {
            let version = t.split('"').nth(2).and_then(|v| v.split_whitespace().next()).filter(|v| v.starts_with(|c: char| c.is_ascii_digit()));
            return Some((u, version.map(str::to_string), strength.to_string()));
        }
    }
    None
}

/// The mods named after a character Advanced Crash Reporter names among the objects the crash was handling ("objects: animRig,
/// NPCPuppet misty.ent"): a mod that changes the character, such as a redesign, is the likeliest cause. Mods in other mods' folders aren't searched.
fn named_after(report: &str, roots: &[&Path], entries: &[Vec<String>], framework: &dyn Fn(&str) -> bool) -> Option<String> {
    let objs = field(report, "Technical")?.split("objects: ").nth(1)?.split(';').next()?;
    let who: Vec<String> = objs.split(", ").filter_map(|o| o.rsplit(' ').next()?.strip_suffix(".ent"))     // not passers-by: "citizen__ep1_tenant_ma.ent"
        .filter(|s| s.len() > 2 && s.bytes().all(|b| b.is_ascii_alphabetic())).map(str::to_lowercase).collect();
    let (mut whom, mut v) = (vec![], vec![]);
    for (r, u) in entries.iter().enumerate().flat_map(|(r, l)| l.iter().map(move |u| (r, u))).filter(|(_, u)| !framework(u)) {
        let f = u.rsplit('/').next().unwrap_or(u);
        let Some(w) = who.iter().find(|w| after(f, w)) else { continue };
        if !whom.contains(w) { whom.push(w.clone()) }
        v.push(if r == roots.len() - 1 { f.to_string() } else { format!("{f} (in {})", name(roots[r])) });
    }
    if v.is_empty() { return None }
    v.sort_by_key(|f| f.to_lowercase());
    if v.len() > 6 { let n = v.len() - 5; v.truncate(5); v.push(format!("{n} more")) }
    let ents: Vec<String> = whom.iter().map(|w| format!("{w}.ent")).collect();
    let names: Vec<String> = whom.iter().map(|w| w[..1].to_uppercase() + &w[1..]).collect();
    Some(format!("The crash report names {}, so try without the mods named after {} first: {}.", list(&ents), list(&names), list(&v)))
}

/// Is a file named after `who` ("misty"), as a word of its name? "!!00_Misty_Goth_Redesign.archive", "TheMistyMod", not "Mistyfied".
fn after(file: &str, who: &str) -> bool {
    let b = file.as_bytes();
    file.to_ascii_lowercase().match_indices(who).any(|(i, _)| (i == 0 || !b[i - 1].is_ascii_alphabetic() || b[i - 1].is_ascii_lowercase() && b[i].is_ascii_uppercase())
        && !b.get(i + who.len()).is_some_and(u8::is_ascii_lowercase))
}

/// What to do when memory runs out: need less of it, or let the system commit more.
const FREE: &str = if cfg!(windows) { "close other programs, or set a larger fixed page file (32 GB, say)" } else { "close other programs, or add swap space" };

/// A field from a crash report's header, such as "Verdict        : Likely culprit: X".
fn field<'a>(report: &'a str, k: &str) -> Option<&'a str> { report.lines().take(40).find_map(|l| l.strip_prefix(k)?.trim_start().strip_prefix(':').map(str::trim)) }

/// Memory at the crash, from a crash report's PC CONFIGURATION: ("47.1 GB of 47.4 GB" committed, the game's "16.3 GB", near the limit?).
fn memory(report: &str) -> Option<(String, String, bool)> {
    let pc = report.lines().skip_while(|l| !l.starts_with("# PC CONFIGURATION"));
    let field = |k: &str| pc.clone().find_map(|l| l.trim_start().strip_prefix(k)?.trim_start().strip_prefix(':').map(str::trim));
    let c = field("Commit charge")?;
    Some((c.split(" (").next()?.to_string(), field("Game process")?.split(" committed").next()?.to_string(), c.contains("NEAR THE LIMIT")))
}

/// The mods Advanced Crash Reporter lists under "Mod hooks on the call path". They ran on the way to the crash, so one of
/// them can be the real cause when the verdict names a framework that many mods call into.
fn call_path_hooks(report: &str) -> Vec<String> {
    report.lines().skip_while(|l| !l.starts_with("Mod hooks on the call path")).skip(1).take_while(|l| !l.trim().is_empty())
        .filter_map(|l| l.trim().split_once('[').filter(|(_, tag)| tag.starts_with("MOD")).map(|(m, _)| m.trim()))
        .map(|m| m.rsplit_once('.').map_or(m, |(stem, _)| stem).to_string()).collect()
}

/// RED4ext plugins built for another game runtime than `exe`, so RED4ext won't load them. Read from the dlls themselves,
/// so this holds before the game is ever launched on a new build.
fn wrong_runtime(roots: &[&Path], exe: [u64; 4]) -> Vec<Refused> {
    let (e, mut out, mut seen) = (show(exe, 4), vec![], vec![]);
    for dir in roots.iter().filter_map(|r| resolve(r, "red4ext/plugins")) {
        for f in files(&dir) {
            let folder = format!("red4ext/plugins/{}", name(&f).to_lowercase());
            if seen.contains(&folder) { continue }                   // the first root (highest MO2 priority) wins
            seen.push(folder.clone());
            let dlls: Vec<PathBuf> = if f.is_dir() { files(&f).collect() } else { vec![f.clone()] };
            for dll in dlls.iter().filter(|p| ext(p, &["dll"])) {
                let Some(b) = read(dll, 64 << 20) else { continue };
                let r = runtimes(&b, exe);
                if r.is_empty() || r.contains(&exe) { continue }
                let r = show(*r.last().unwrap(), 4);
                out.push(Refused { folder: folder.clone(), name: name(&f), version: pe_version(dll).map(|(v, _)| show([v[0], v[1], v[2], 0], 3)),
                    why: format!("{} is built for {} game version (exe {r}, yours is {e}), so RED4ext won't load it. It needs an update.", name(dll), older(&r, &e)), near: false });
                break;
            }
        }
    }
    out
}

/// The Microsoft Visual C++ runtime's version (msvcp140.dll in System32): None where it can't be checked (outside
/// Windows, or unreadable), Some(None) when it isn't installed.
fn vc_runtime() -> Option<Option<String>> {
    if !cfg!(windows) { return None }
    let dll = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join("msvcp140.dll");
    if !dll.is_file() { return Some(None) }
    pe_version(&dll).map(|(f, _)| Some(show(f, 3)))
}

/// When the game's own newest copy of each file in `want` was packed: hash -> FILETIME.
fn vanilla(game: &Path, want: &[u64]) -> BTreeMap<u64, i64> {
    let mut v = BTreeMap::new();
    for (k, t) in ["archive/pc/content", "archive/pc/ep1"].iter().filter_map(|d| resolve(game, d)).flat_map(|d| files(&d))
        .filter(|p| ext(p, &["archive"])).filter_map(|p| packed(&p, want)).flatten() {
        let e = v.entry(k).or_insert(t);
        *e = (*e).max(t);
    }
    v
}

/// A mod entry's name without any version in it: "archive/pc/mod/IAC 2.31 - Basilisk.xl" -> "archive/pc/mod|.xl|iac basilisk".
/// None if the name is nothing but a version.
fn base(u: &str) -> Option<String> {
    let (dir, file) = u.rsplit_once('/').unwrap_or(("", u));
    let low = file.to_lowercase();
    let ext = [".archive.xl", ".xl", ".archive", ".reds", ".asi", ".yaml", ".yml", ".tweak"].into_iter().find(|e| low.ends_with(e)).unwrap_or("");
    let words: Vec<&str> = low[..low.len() - ext.len()].split(|c: char| !c.is_alphanumeric() && c != '.').map(|t| t.trim_matches('.'))
        .filter(|t| !t.is_empty() && !t.strip_prefix('v').unwrap_or(t).split('.').all(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))).collect();
    (!words.is_empty()).then(|| format!("{}|{ext}|{}", dir.to_lowercase(), words.join(" ")))
}

/// When a file, or the newest file in a folder, was last modified.
fn newest(p: &Path) -> Option<SystemTime> {
    let m = fs::symlink_metadata(p).ok()?;
    if !m.is_dir() { return m.modified().ok() }
    let mut t = None;
    walk(p, 0, &mut |f: PathBuf| t = t.max(fs::metadata(f).and_then(|m| m.modified()).ok()));
    t
}

/// Two files with the same bytes (only read when their sizes match and they're under 64 MB).
fn same(a: &Path, b: &Path) -> bool {
    let len = |p: &Path| fs::symlink_metadata(p).ok().filter(fs::Metadata::is_file).map(|m| m.len());
    matches!((len(a), len(b)), (Some(x), Some(y)) if x == y && x < 64 << 20) && read(a, 64 << 20) == read(b, 64 << 20)
}

/// A **Backup** whose mod has a newer version installed: each backed-up entry that has one, with the installed entry.
pub struct Updated { pub backup: Backup, pub newer: Vec<(String, String)> }

/// The backups whose mods were updated since: an entry in the same mod folder with the same name, or the same name with
/// another version in it (IAC 2.31 -> IAC 2.5), is installed, modified later and not a copy of the backed-up file.
/// Dates, not the numbers in names, tell which is newer: authors number versions differently (2.31 came before 2.5).
fn updated(roots: &[&Path], entries: &[Vec<String>], backups: Vec<Backup>) -> Vec<Updated> {
    let have: Vec<(usize, &String, String)> = entries.iter().enumerate().flat_map(|(r, l)| l.iter().filter_map(move |u| Some((r, u, base(u)?)))).collect();
    backups.into_iter().filter_map(|b| {
        let newer: Vec<(String, String)> = b.paths.iter().filter_map(|p| {
            let (k, was, old) = (base(p)?, b.dir.join(p), newest(&b.dir.join(p))?);
            have.iter().find(|(r, u, hk)| *hk == k && newest(&roots[*r].join(u)).is_some_and(|t| t > old) && !same(&roots[*r].join(u), &was))
                .map(|(_, u, _)| (p.clone(), (*u).clone()))
        }).collect();
        (!newer.is_empty()).then_some(Updated { backup: b, newer })
    }).collect()
}

/// What the scan needs from outside the game folder.
pub struct Env {
    pub vc: Option<Option<String>>,     // see vc_runtime
    pub wine: Option<Vec<String>>,      // DLLs Wine loads from the game folder (Linux, Steam/Proton); None if unknown
    pub net: crate::net::List,          // the Framework Net's list
    pub mac: bool,                      // the Mac game: read-only, and only what it can load is checked
    pub menu: Option<PathBuf>,          // the Public folder the game's Mods menu downloads into (see locate::public); None if unknown
}

impl Env {
    pub fn of(game: &Path, net: crate::net::List) -> Self {
        Self { vc: vc_runtime(), wine: crate::locate::wine_overrides(game), net, mac: cfg!(target_os = "macos"), menu: crate::locate::public(game) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Status { Red, Gray, Green }

/// Which same-named entries Remove offers with a mod's own: none, only files beside them in the same mod folder (an
/// old file's .xl, not a folder holding the mod's current version), or any.
#[derive(Clone, Copy, PartialEq)]
enum Kin { No, Beside, Any }

/// Why Remove offers an entry: the mod's own, a **Companion** (same name), part of an add-on that builds on the
/// named entry, or a **Stray** of the mod's.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Part { Own, Kin, Uses(String), Stray }

pub struct Row {
    pub name: String, pub nexus_id: Option<u32>, pub version: Option<String>, pub status: Status, pub why: String, pub notes: Vec<Note>,
    pub remove: Vec<(String, Part)>,    // red mods: its entries in the game folder, then those of the add-ons that build on it
    pub mo2: Vec<String>,               // red mods: the Mod Organizer 2 mods that hold its files or such an add-on
    pub vortex: Vec<String>,            // red mods: the Vortex mods that hold them, to disable there
}

pub struct Report {
    pub game: PathBuf,
    pub build: Option<String>,      // e.g. "2.5"
    pub exe: Option<String>,        // the exe's file version, e.g. "3.0.88.46235"
    pub banner: Option<(bool, String)>,   // (is a warning, text); a draft list is only a notice
    pub rows: Vec<Row>,             // sorted: red, gray, green, then by name
    pub unlisted: Vec<String>,      // native plugins the list doesn't know
    pub last: Option<Last>,         // what the logs say about the last launch
    pub crash_reporter: bool,       // Advanced Crash Reporter is installed: without it no crash is ever seen
    pub updated: Vec<Updated>,      // backups whose mods have a newer version installed
    pub vortex: bool,               // Vortex deployed mods into the game folder
    pub net: crate::net::Net,       // the Framework Net: cores, overlaps and details
    pub mac: bool,                  // the Mac game, checked read-only
    pub installed: std::sync::Arc<crate::net::Installed>,   // what the Pre-install check compares a Candidate with
}

/// What the app checks on a Mac, where only redscript runs.
pub const MAC_NOTE: &str = "macOS: this app only reports here, and never moves or deletes anything. The Mac game runs redscript but no other framework, \
so it checks script imports, mods that need a framework macOS doesn't have, and mods installed twice.";

/// What the app does with **Mods menu mods**, next to how many it found.
pub const MENU_NOTE: &str = "Report only: the app never changes them and doesn't read which are enabled.";

/// Advanced Crash Reporter's Nexus mod ID, for the note shown when it isn't installed.
pub const CRASH_REPORTER: u32 = 34403;
/// Why the app can't see a crash without Advanced Crash Reporter.
pub const NO_CRASH_REPORTER: &str = "Crashes aren't shown: Advanced Crash Reporter isn't installed. Without it the app can't see a crash or the mod behind it, \
and a crash at one scene or place usually comes from a mod that changes what loads there (an appearance, body or animation mod), not from one this list flags. \
Install it, crash once more, then rescan.";

/// Checks the game folder, plus any Mod Organizer 2 mod folders (each laid over the game folder), against the manifest.
pub fn check(m: &Manifest, net: &crate::net::List, game: &Path, mo2: &[PathBuf]) -> Result<Report, String> { scan(m, game, mo2, &Env::of(game, net.clone())) }

pub fn scan(m: &Manifest, game: &Path, mo2: &[PathBuf], env: &Env) -> Result<Report, String> {
    use Status::*;
    let exe = resolve(game, "bin/x64/Cyberpunk2077.exe");
    if exe.is_none() && !(env.mac && crate::locate::is_game(game)) {
        return Err(format!("Cyberpunk2077.exe wasn't found in {}. Choose the folder that holds bin, archive and r6.", game.display()))
    }
    let vi = exe.as_deref().and_then(pe_version);
    let build = vi.map(|v| show(v.1, 2)).or_else(|| env.mac.then(|| crate::locate::mac_build(game)).flatten());
    let exe_v = vi.map(|v| show(v.0, 4));
    let roots: Vec<&Path> = mo2.iter().map(PathBuf::as_path).chain([game]).collect();
    let find = |rel: &str| roots.iter().find_map(|r| resolve(r, rel));
    let there = |x: &str| match marked(x) {                         // a pattern path: installed, or a file whose first lines hold the text (or don't)
        Some((f, want, t)) => file_says(find(f), want, t),
        None => find(x).is_some(),
    };
    let meta: Vec<(Option<String>, Option<u32>)> = roots.iter().map(|r| if *r == game { (None, None) } else { crate::locate::mo2_meta(r) }).collect();
    let meta_of = |rel: &str| roots.iter().position(|r| resolve(r, rel).is_some()).map_or((None, None), |i| meta[i].clone());   // an MO2 mod's version and id

    // For Back up and remove: every mod entry in each root. A red mod's entries are the ones its own paths point into,
    // plus (with `kin`) entries elsewhere that share its name, such as a plugin's scripts. Frameworks are never included.
    let entries: Vec<Vec<String>> = roots.iter().map(|r| MOD_DIRS.iter().chain(&["bin/x64/plugins"]).filter_map(|d| resolve(r, d))
        .flat_map(|d| files(&d)).filter_map(|p| p.strip_prefix(r).ok().map(|x| x.to_string_lossy().replace('\\', "/")))
        .filter(|rel| whole(rel)).collect()).collect();
    // A framework's entries, and its other entries by name (such as r6/scripts/Audioware), even when a newer list leaves it out
    let protect: Vec<String> = m.framework.iter().chain(&BUILT.framework).flat_map(|e| e.detect.iter().chain(&e.parts)).filter_map(|d| unit(d)).collect();
    let framework = |u: &str| protect.iter().any(|p| wild(p, u) || wild(&key(p), &key(u)));
    let vortex = crate::locate::vortex(game);                        // entry -> the Vortex mod that deployed it
    let owner = |u: &str| vortex.get(&u.to_lowercase()).cloned();
    let mut last = exe_v.as_deref().filter(|_| !env.mac).and_then(|e| last_launch(&roots, e, &framework, &entries));
    let dir = |u: &str| u.rsplit_once('/').map_or(String::new(), |x| x.0.to_lowercase());
    let matching = |own: &[String], kin: Kin| {                     // (root, entry, own?), its own first
        let keys: Vec<(String, String, String)> = own.iter().map(|u| (key(u), stem(u), dir(u))).filter(|k| !k.0.is_empty()).collect();
        let mut v: Vec<(usize, String, bool)> = entries.iter().enumerate().flat_map(|(r, list)| list.iter().map(move |u| (r, u))).filter_map(|(r, u)| {
            let mine = own.iter().any(|o| wild(o, u));
            // across folders by key; beside a leftover only by its exact stem, so a current version renamed for load order isn't taken
            let same = kin != Kin::No && keys.iter().any(|(k, s, d)| if kin == Kin::Any { wild(k, &key(u)) } else { wild(s, &stem(u)) && *d == dir(u) && roots[r].join(u).is_file() });
            ((mine || same) && !framework(u)).then(|| (r, u.clone(), mine))
        }).collect();
        v.sort_by_key(|(_, u, mine)| (!mine, u.to_lowercase()));
        v
    };
    // ...then the add-ons whose scripts build on what it takes from the game folder (the last root), with their companions
    let (g, index) = (roots.len() - 1, scripts(&roots));
    // ...and its **Strays**, which a file-reading pattern's `remove` names next to the entries they go with
    let strays: Vec<(Vec<&String>, Vec<&String>)> = m.pattern.iter().filter(|p| p.reads()).map(|p| p.remove.iter().partition(|x| whole(x))).collect();
    let pieces = |own: &[String], kin: Kin| {
        let own: Vec<String> = own.iter().filter_map(|p| unit(p)).collect();
        let mut found: Vec<(usize, String, Part)> = matching(&own, kin).into_iter().map(|(r, u, mine)| (r, u, if mine { Part::Own } else { Part::Kin })).collect();
        let gone: Vec<(usize, String)> = found.iter().filter(|f| f.0 == g).map(|f| (g, f.1.clone())).collect();
        if !gone.is_empty() {
            let mut users = addons(&index, gone);
            users.sort_by_key(|(_, u, _)| u.to_lowercase());
            for (r, u, base) in users.into_iter().filter(|(_, u, _)| !framework(u)) {
                let n = base.rsplit('/').next().unwrap_or(&base);
                let by = Part::Uses(n.strip_suffix(".reds").unwrap_or(n).to_string());
                if r == g { found.extend(matching(std::slice::from_ref(&u), Kin::Any).into_iter().map(|(r, u, _)| (r, u, by.clone()))) }
                else { found.push((r, u, by)) }
            }
        }
        let taken: Vec<String> = found.iter().filter(|f| f.0 == g && owner(&f.1).is_none()).map(|f| f.1.clone()).collect();
        for (_, single) in strays.iter().filter(|(with, _)| taken.iter().any(|u| with.iter().any(|w| wild(w, u)))) {
            let file = |s: &&String| {                              // every file its name matches, in an entry the scan listed
                let (d, n) = s.rsplit_once('/')?;
                let mut v: Vec<String> = files(&resolve(game, d)?).filter(|p| wild(n, &name(p)) && p.symlink_metadata().is_ok_and(|m| m.is_file()))
                    .filter_map(|p| Some(p.strip_prefix(game).ok()?.to_string_lossy().replace('\\', "/"))).collect();
                v.sort();
                Some(v)
            };
            found.extend(single.iter().filter_map(file).flatten().filter(|f| unit(f).is_none_or(|u| entries[g].iter().any(|e| e.eq_ignore_ascii_case(&u)) && !framework(&u) && owner(&u).is_none()))
                .map(|f| (g, f, Part::Stray)));
        }
        let (mut here, mut mo2, mut vtx): (Vec<(String, Part)>, Vec<String>, Vec<String>) = (vec![], vec![], vec![]);
        for (r, u, part) in found {
            if r != g { if !mo2.contains(&name(roots[r])) { mo2.push(name(roots[r])) } }
            else if let Some(o) = owner(&u) { if !vtx.contains(&o) { vtx.push(o) } }   // Vortex would put it back: disable it there
            else if !here.iter().any(|(h, _)| *h == u) { here.push((u, part)) }
        }
        (here, mo2, vtx)
    };
    let mut refused = vi.map_or(vec![], |v| wrong_runtime(&roots, v.0));
    for r in last.iter().flat_map(|l| &l.refused) { if !refused.iter().any(|x| x.folder == r.folder) { refused.push(r.clone()) } }
    let declared: Vec<&str> = index.iter().filter_map(|s| s.module.as_deref()).collect();
    for (_, u, mods) in unresolved(&index).into_iter().filter(|(_, u, _)| !framework(u)) {
        let n = u.rsplit('/').next().unwrap_or(&u);
        let r = Refused { folder: u.to_lowercase(), name: n.strip_suffix(".reds").unwrap_or(n).to_string(), version: None, near: false, why: format!(
            "redscript will fail to compile it at your next launch, which stops every script mod. {}", crate::net::missing(&mods, &declared)) };
        if !refused.iter().any(|x| x.folder == r.folder) { refused.push(r) }
    }
    // the Framework Net: cores, overlaps and the certain breaks among them
    let mut have: BTreeSet<String> = m.framework.iter().filter(|e| e.detect.iter().any(|d| find(d).is_some())).map(|e| e.name.clone()).collect();
    // redscript 1.0 can't compile a call two same-signature functions match; 0.5 runs the first
    let k = b"multiple functions or methods match";
    if find("engine/tools/scc_lib.dll").and_then(|p| read(&p, 32 << 20)).is_some_and(|b| b.windows(k.len()).any(|w| w == k)) { have.insert("redscript 1.0".into()); }
    let mut mods = crate::net::mods(&roots, &entries, &index, &owner, &framework, &env.net);
    for x in &mut mods { x.version = meta.get(x.root).and_then(|m| m.0.clone()) }
    // **Mods menu mods** (none on a Mac, where the game's folder for them isn't known), with each one's archives for the sound index patterns below
    let menu = if env.mac { vec![] } else { crate::net::menu(env.menu.as_deref(), game) };
    let menu_archives: Vec<(String, PathBuf)> = menu.iter().flat_map(|x| x.facts.archives.iter().map(|a| (x.name.clone(), a.1.clone()))).collect();
    mods.extend(menu);
    let fw: BTreeSet<String> = index.iter().filter(|s| framework(&s.unit)).filter_map(|s| s.module.clone()).collect();
    let net = crate::net::net(&mut mods, &env.net, &|f| have.contains(f), &fw, env.mac, None);
    for b in &net.breaks {
        let r = Refused { folder: b.entry.to_lowercase(), name: b.name.clone(), version: None, near: false, why: b.why.clone() };
        if !refused.iter().any(|x| x.folder == r.folder) { refused.push(r) }
    }

    let entry = build.as_deref().and_then(|b| m.build.iter().find(|x| cmp_ver(&x.game, b).is_eq()));
    let latest = m.build.iter().map(|x| x.game.as_str()).max_by(|a, b| cmp_ver(a, b)).map(cdpr);
    let b = build.as_deref().map_or_else(|| "unknown".into(), cdpr);
    let banner = match (entry, latest) {
        _ if build.is_none() => Some((true, "The game build couldn't be read from Cyberpunk2077.exe, so nothing can be confirmed.".to_string())),
        (Some(e), _) if !e.confirmed => Some((false, format!("The list for game {b} is a draft that hasn't passed a launch test yet, so nothing is marked OK."))),
        (Some(_), _) => None,
        (None, Some(l)) if patch(&b) > patch(&l) => Some((true, format!(
            "Your game ({b}) is newer than this compatibility list (up to {l}). Frameworks aren't confirmed for it yet, so hold off on launching with mods until the list is updated. Red rows come from problems seen on earlier game builds."))),
        (None, _) => Some((true, format!("This compatibility list doesn't cover game {b}, so nothing can be confirmed."))),
    };

    let mut state: BTreeMap<&str, Option<Status>> = BTreeMap::new();   // framework -> status, None = not installed
    let (mut rows, mut installed) = (vec![], vec![]);                  // installed: the entries that have a row
    let mut claimed: Vec<String> = vec![];                             // plugin folders that have a row
    for (i, e) in m.entries().enumerate().filter(|_| !env.mac) {      // the Mac game loads no framework but redscript
        let fw = i < m.framework.len();
        if e.detect.iter().all(|d| find(d).is_none()) { if fw { state.insert(&e.name, None); } continue }
        installed.push(e);
        let native = e.detect.first().and_then(|d| find(d)).filter(|p| p.is_file() && ext(p, &["dll", "exe", "asi"]));
        let bytes = native.and_then(|p| read(&p, 512 << 20));
        let version = bytes.as_deref().and_then(pe_version_in).map(|(f, _)| show([f[0], f[1], f[2], 0], 3)).or_else(|| e.detect.first().and_then(|d| meta_of(d).0));
        // a release made for a later game patch than this one, by its own "updated to patch X or newer" message (RED4ext's)
        let newer = bytes.as_deref().filter(|_| build.is_some()).and_then(needs_patch).filter(|n| too_new(n, &b));
        let folders: Vec<String> = e.detect.iter().filter_map(|d| mod_folder(d)).collect();
        claimed.extend(folders.iter().cloned());
        let refusal = refused.iter().find(|r| folders.contains(&r.folder));
        let no_override = env.wine.as_ref().and_then(|w| e.parts.iter().filter_map(|p| loader(p)).find(|l| !w.contains(l)));
        let vc = e.vcredist.as_ref().zip(env.vc.as_ref()).filter(|(need, have)| have.as_ref().is_none_or(|h| cmp_ver(h, need).is_lt()));
        let need = |s: Option<Status>| e.needs.iter().find(|n| state.get(n.as_str()).copied().flatten() == s);
        let missing = e.needs.iter().find(|n| state.get(n.as_str()).is_some_and(Option::is_none));
        let notes: Vec<Note> = e.notes.iter().filter(|n| build.as_deref().is_some_and(|b| cmp_ver(&n.build, b).is_eq())).cloned().collect();
        let min = build.as_deref().and_then(|b| e.min.iter().find(|(k, _)| cmp_ver(k, b).is_eq())).map(|(_, v)| v);
        let (status, why) = if let Some(r) = refusal { (Red, r.why.clone()) }
            else if let Some(n) = newer { (Red, format!(
                "This release is for game patch {n} or newer, so it won't start on game {b} and nothing that needs it will load. Install the newest {} release made for game {b}, or update the game.", e.name)) }
            else if let Some(p) = e.parts.iter().find(|p| find(p).is_none()) { (Red, format!("{p} is missing, so it can't load. Reinstall {}.", e.name)) }
            else if let Some(l) = no_override { (Red, format!(
                "Wine loads its own {l}.dll unless told otherwise, so this won't load. Add the Steam launch option WINEDLLOVERRIDES=\"winmm,version=n,b\" %command%.")) }
            else if let Some((need, have)) = vc { (Red, match have {
                Some(h) => format!("Needs the Microsoft Visual C++ Redistributable (x64) {need} or newer, but this PC has {h}."),
                None => format!("Needs the Microsoft Visual C++ Redistributable (x64) {need} or newer, which isn't installed."),
            }) }
            else if !notes.is_empty() { (Red, format!("Known problem on game {b}.")) }
            else if let Some(n) = missing { (Red, format!("Needs {n}, which isn't installed.")) }
            else if let Some(n) = need(Some(Red)) { (Red, format!("Needs {n}, which is likely to break.")) }
            // a draft build listed before its frameworks are: build-locked ones stay red, others with a `min` elsewhere stay unconfirmed
            else if e.build_locked && (entry.is_none() || min.is_none()) { (Red, format!("Each release is built for one game build, and this list has none for {b} yet. Expect it to need an update.")) }
            else if entry.is_none() || (min.is_none() && !e.min.is_empty()) { (Gray, format!("Not confirmed for game {b} yet.")) }
            else if let (Some(min), Some(v)) = (min, &version) && cmp_ver(v, min).is_lt() { (Red, format!("Version {v} is older than {min}, the lowest known to work on game {b}.")) }
            else if let (Some(min), None) = (min, &version) { (Gray, format!("Its version couldn't be read. It should be {min} or newer.")) }
            else if !entry.is_some_and(|x| x.confirmed) { (Gray, format!("Matches the list for game {b}, which isn't confirmed by a launch test yet.")) }
            else if let Some(n) = need(Some(Gray)) { (Gray, format!("Needs {n}, which isn't confirmed.")) }
            else { (Green, format!("OK for game {b}.")) };
        if fw { state.insert(&e.name, Some(status)); }
        let (remove, mo2, vortex) = if status == Red && !fw { pieces(&[&e.detect[..], &e.parts[..]].concat(), Kin::Any) } else { (vec![], vec![], vec![]) };
        rows.push(Row { name: e.name.clone(), nexus_id: Some(e.nexus_id), version, status, why, notes, remove, mo2, vortex });
    }
    // Advanced Crash Reporter blames the framework a crash passed through, which is often a bystander: say so when it's fine
    if let Some((c, _)) = last.as_mut().and_then(|l| l.crash.as_mut()) && entry.is_some() && !c.contains("ran out of memory")
        && let Some(f) = m.framework.iter().find(|f| c.contains(&format!("culprit: {}", f.name)) && state.get(f.name.as_str()).copied().flatten().is_some_and(|s| s != Red)) {
        *c += &format!(" {} itself matches the list for game {b}, so a mod that uses it is the likelier cause.", f.name);
    }
    for f in &m.framework {                                  // missing frameworks matter only when something installed needs them
        let mut users: Vec<String> = installed.iter().filter(|e| e.needs.contains(&f.name)).map(|e| e.name.clone()).collect();
        let more = mods.iter().filter(|x| x.facts.uses.contains(f.name.as_str()) && !users.contains(&x.name)).count();   // from their file types
        if more > 0 { users.push(if users.is_empty() { count(more, "mod") } else { format!("{more} more") }) }
        if state.get(f.name.as_str()).is_some_and(Option::is_none) && !users.is_empty() {
            rows.push(Row { name: f.name.clone(), nexus_id: Some(f.nexus_id), version: None, status: Red, notes: vec![], remove: vec![], mo2: vec![], vortex: vec![],
                            why: format!("Not installed, but {} need{} it.", list(&users), if users.len() == 1 && more <= 1 { "s" } else { "" }) });
        }
    }
    for r in refused.iter().filter(|r| !claimed.contains(&r.folder)) {   // unlisted mods the last launch shows broken
        // a file inside a mod is left to the player, and so is a name with a `*`, which would match other mods too
        let (remove, mo2, vortex) = if whole(&r.folder) && !r.folder.contains('*') { pieces(std::slice::from_ref(&r.folder), if r.near { Kin::Beside } else { Kin::Any }) } else { (vec![], vec![], vec![]) };
        let (v, id) = meta_of(&r.folder);
        rows.push(Row { name: r.name.clone(), nexus_id: id, version: r.version.clone().or(v), status: Red, why: r.why.clone(), notes: vec![], remove, mo2, vortex });
    }
    // Patterns that look inside mod archives: each archive's index is read once, and the game's own copies only if one holds a file
    let looks: Vec<Inner> = m.pattern.iter().flat_map(|p| &p.all).filter_map(|x| inner(x)).collect();
    let at = |rel: &str, (d, g, _): &Inner| rel.rsplit_once('/').is_some_and(|(pd, f)| pd.eq_ignore_ascii_case(d) && wild(g, f));
    let want: Vec<u64> = looks.iter().map(|l| l.2).collect();
    let mut held = vec![];                                             // (root, archive, the files it holds and when each was packed)
    for (r, root) in roots.iter().enumerate() {
        for p in looks.iter().filter_map(|l| resolve(root, &l.0)).collect::<HashSet<_>>().into_iter().flat_map(|d| files(&d)) {
            let Ok(rel) = p.strip_prefix(root).map(|x| x.to_string_lossy().replace('\\', "/")) else { continue };
            if looks.iter().any(|l| at(&rel, l)) && let Some(got) = packed(&p, &want).filter(|g| !g.is_empty()) { held.push((r, rel, got)) }
        }
    }
    // ...and each Mods menu mod's, as if in archive/pc/mod, under a root past the last one, so nothing is offered for removal
    for (k, (_, p)) in menu_archives.iter().enumerate() {
        let rel = format!("archive/pc/mod/{}", name(p));
        if looks.iter().any(|l| at(&rel, l)) && let Some(got) = packed(p, &want).filter(|g| !g.is_empty()) { held.push((roots.len() + k, rel, got)) }
    }
    let ours = if held.is_empty() { BTreeMap::new() } else { vanilla(game, &want) };
    let mut flagged: Vec<(usize, &str)> = vec![];
    let applies = |p: &&Pattern| p.build.as_deref().is_none_or(|pb| build.as_deref().is_some_and(|b| cmp_ver(pb, b).is_eq()));
    for p in m.pattern.iter().filter(applies) {
        if !p.all.iter().all(|x| inner(x).is_some() || there(x)) || p.none.iter().any(|x| find(x).is_some()) { continue }
        let deep: Vec<Inner> = p.all.iter().filter_map(|x| inner(x)).collect();
        if deep.is_empty() {
            let (remove, mo2, vortex) = pieces(&p.remove.iter().filter(|x| !p.reads() || whole(x)).cloned().collect::<Vec<_>>(), Kin::No);
            rows.push(Row { name: p.name.clone(), nexus_id: p.nexus_id, version: None, status: Red, notes: vec![], remove, mo2, vortex,
                            why: format!("{} ({}, {})", p.text, p.source, p.date) });
            continue
        }
        // each archive whose copy of every such file is older than the game's own: made for an earlier patch
        for (r, rel, got) in &held {
            let old = |l: &Inner| { let (t, v) = (got.iter().find(|x| x.0 == l.2)?.1, *ours.get(&l.2)?); (at(rel, l) && t > 0 && t < v).then_some((t, v)) };
            let Some(old) = deep.iter().map(old).collect::<Option<Vec<_>>>() else { continue };
            if flagged.contains(&(*r, rel.as_str())) { continue }
            flagged.push((*r, rel));
            let day = |t: i64| crate::remove::date(t / 864_000_000_000 - 134_774);       // FILETIME counts 100 ns from 1601
            let menu_mod = r.checked_sub(roots.len()).map(|k| &menu_archives[k].0);       // a Mods menu mod's, fixed in the game's Mods menu
            let (remove, mo2, vortex) = if menu_mod.is_some() { Default::default() } else { pieces(std::slice::from_ref(rel), Kin::Any) };
            let file = rel.rsplit('/').next().unwrap_or(rel);
            rows.push(Row { name: menu_mod.cloned().unwrap_or_else(|| file.rsplit_once('.').map_or(file, |x| x.0).to_string()), nexus_id: None, version: None, status: Red, notes: vec![], remove, mo2, vortex,
                            why: format!("{} Its copy is from {}, the game's from {} ({}, {}).{}", p.text, day(old[0].0), day(old[0].1), p.source, p.date,
                                         menu_mod.map_or(String::new(), |_| format!(" It's {file} in a Mods menu mod: disable that mod in the game's Mods menu if it's enabled. \
                                                                                     The app can't tell whether it is, so this stays red while the mod is downloaded."))) });
        }
    }
    rows.sort_by_key(|r| (r.status, r.name.to_lowercase()));

    let detects: Vec<String> = m.entries().flat_map(|e| &e.detect).map(|d| d.replace('\\', "/").to_lowercase()).collect();
    let listed = |p: &Path| roots.iter().filter_map(|r| p.strip_prefix(r).ok()).any(|rel| {   // a detect path is p or inside it
        let rel = rel.to_string_lossy().replace('\\', "/").to_lowercase();
        detects.iter().any(|d| d.strip_prefix(&rel).is_some_and(|t| t.is_empty() || t.starts_with('/')))
    });
    let mut unlisted: Vec<String> = roots.iter().flat_map(|r| {
        let dirs = resolve(r, "red4ext/plugins").into_iter().flat_map(|p| files(&p)).filter(|p| p.is_dir());
        let asi = resolve(r, "bin/x64/plugins").into_iter().flat_map(|p| files(&p)).filter(|p| ext(p, &["asi"]));
        dirs.chain(asi).collect::<Vec<_>>()
    }).filter(|p| !listed(p)).map(|p| name(&p)).filter(|n| !rows.iter().any(|r| r.status == Red && r.name.eq_ignore_ascii_case(n))
        && !refused.iter().any(|r| r.folder == format!("red4ext/plugins/{}", n.to_lowercase()))).collect();
    unlisted.sort_by_key(|n| n.to_lowercase());
    unlisted.dedup();
    let crash_reporter = ["bin/x64/plugins/AdvancedCrashReporter.asi", "bin/x64/plugins/AdvancedCrashReporter"].iter().any(|p| find(p).is_some());
    let updated = updated(&roots, &entries, crate::remove::list(game));
    let vortex = ["", "archive/pc/mod"].iter().filter_map(|d| resolve(game, d)).flat_map(|d| files(&d)).any(|f| name(&f).to_lowercase().starts_with("vortex.deployment"));
    let banner = if env.mac { Some((false, MAC_NOTE.to_string())) } else { banner };
    if env.mac { for r in &mut rows { r.remove.clear() } }         // a Mac only reports: nothing is offered for removal
    let installed = std::sync::Arc::new(crate::net::Installed { has: have,
        frameworks: m.framework.iter().map(|e| (e.name.clone(), e.detect.iter().chain(&e.parts).cloned().collect())).collect(),
        mods, fw, mac: env.mac, game: game.to_path_buf(), build: build.clone(), clashes: m.pattern.iter().filter(applies).filter(|p| p.reads()).cloned().collect(), ..Default::default() });
    Ok(Report { game: game.to_path_buf(), build, exe: exe_v, banner, rows, unlisted, last, crash_reporter: crash_reporter || env.mac, updated, vortex, net, mac: env.mac, installed })
}

/// Plain-text report, for `--report` and the tests.
pub fn text(r: &Report, source: &str, updated: &str) -> String {
    let mut s = format!("Game build {} (exe {}). Compatibility list {updated}, {source}.\n",
                        r.build.as_deref().map_or_else(|| "unknown".into(), cdpr), r.exe.as_deref().unwrap_or("unknown"));
    if r.net.menu > 0 { s += &format!("Mods menu: {} downloaded. {MENU_NOTE}\n", count(r.net.menu, "mod")) }
    if let Some((_, b)) = &r.banner { s += &format!("! {b}\n") }
    if !r.crash_reporter { s += &format!("{NO_CRASH_REPORTER} {}\n", nexus_url(CRASH_REPORTER)) }
    if let Some(l) = &r.last {
        s += &format!("Last launch: {}\n", l.when);
        if let Some((c, p)) = &l.crash { s += &format!("! {c} ({p})\n") }
        if let Some(m) = &l.memory { s += &format!("! {m}\n") }
        if let Some(m) = &l.lead { s += &format!("! {m}\n") }
        for (w, m) in &l.errors { s += &format!("\terror: {w}: {m}\n") }
    }
    for x in &r.rows {
        s += &format!("{:?}\t{}\t{}\t{}\t{}\n", x.status, x.name, x.version.as_deref().unwrap_or("-"), x.why, x.nexus_id.map_or_else(|| "-".into(), nexus_url));
        for n in &x.notes { s += &format!("\tnote: {} ({}, {})\n", n.text, n.source, n.date) }
        let take = |(p, k): &(String, Part)| match k { Part::Uses(b) => format!("{p} (builds on {b})"), Part::Stray => format!("{p} (single file)"), _ => p.clone() };
        if !x.remove.is_empty() { s += &format!("\tcan remove: {}\n", x.remove.iter().map(take).collect::<Vec<_>>().join(", ")) }
        if !x.mo2.is_empty() { s += &format!("\tin Mod Organizer 2: {}\n", x.mo2.join(", ")) }
        if !x.vortex.is_empty() { s += &format!("\tin Vortex: {}\n", x.vortex.join(", ")) }
    }
    if !r.unlisted.is_empty() { s += &format!("Unlisted native plugins: {}\n", r.unlisted.join(", ")) }
    let n = &r.net;
    if !(n.cores.is_empty() && n.overlaps.is_empty() && n.details.is_empty() && n.notice.is_none()) {
        s += &format!("Framework Net: {}, {}, {} engine-reaching\n", count(n.cores.len(), "core"), count(n.overlaps.len(), "overlap"), n.engine);
        if let Some(t) = &n.notice { s += &format!("\tnotice: {t}\n") }
        for (tag, rows) in [("core", &n.cores), ("overlap", &n.overlaps), ("detail", &n.details)] {
            for x in rows { s += &format!("\t{tag}: {}\n", x.title); for l in &x.lines { s += &format!("\t\t{l}\n") } }
        }
    }
    for u in &r.updated {
        s += &format!("Updated since its backup: {} ({})\n", u.backup.name, u.backup.dir.display());
        for (old, new) in &u.newer { s += &format!("\t{old} -> {new}\n") }
    }
    s
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Duration;

    /// A fake game folder: a Cyberpunk2077.exe reporting `game`, plus `files` (path, file version or None).
    fn install(name: &str, game: [u16; 4], files: &[(&str, Option<[u16; 4]>)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("ccc-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let pe = |v: [u16; 4], p: [u16; 4]| {
            let w = |a: [u16; 4], i: usize| ((u32::from(a[i]) << 16) | u32::from(a[i + 1])).to_le_bytes();
            [&b"MZ junk "[..], &[0xBD, 0x04, 0xEF, 0xFE, 0, 0, 1, 0], &w(v, 0), &w(v, 2), &w(p, 0), &w(p, 2)].concat()
        };
        for (rel, v, p) in [("bin/x64/Cyberpunk2077.exe", Some([3, 0, 88, 46235]), game)].into_iter().chain(files.iter().map(|&(r, v)| (r, v, [0; 4]))) {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, v.map_or(vec![], |v| pe(v, p))).unwrap();
        }
        root
    }

    /// A RED4ext plugin whose Query() sets PluginInfo::runtime to `rt` (mov rax, imm64), as compilers emit it.
    fn plugin(rt: [u16; 4]) -> Vec<u8> {
        let mut b = b"MZ code \x48\xB8".to_vec();
        b.extend(rt.iter().flat_map(|x| x.to_le_bytes()));
        b.extend(b"\x48\x89\x41\x30 \x48\xB8\x03\x00\x00\x00\x26\x00\x00\x00");   // + an unrelated constant
        b
    }

    const LIST: &str = r#"
        schema = 1
        updated = "2026-11-04"
        build = [{ game = "2.5", confirmed = true }]
        [[framework]]
        name = "RED4ext"
        nexus_id = 2380
        detect = ["red4ext/RED4ext.dll"]
        min = { "2.5" = "1.31.0" }
        [[framework]]
        name = "CET"
        nexus_id = 107
        detect = ["bin/x64/plugins/cyber_engine_tweaks.asi"]
        build_locked = true
        min = { "2.5" = "1.38.0" }
        [[framework]]
        name = "ArchiveXL"
        nexus_id = 4198
        detect = ["red4ext/plugins/ArchiveXL/ArchiveXL.dll"]
        needs = ["RED4ext"]
        [[mod]]
        name = "Equipment-EX"
        nexus_id = 6945
        detect = ["r6/scripts/EquipmentEx"]
        needs = ["ArchiveXL"]
        [[mod]]
        name = "Rain"
        nexus_id = 1
        detect = ["archive/pc/mod/rain.archive"]
        notes = [{ build = "2.5", text = "Flickers at night", source = "Nexus comments", date = "2026-11-04" }]
    "#;

    const NO_ENV: Env = Env { vc: None, wine: None, net: crate::net::List::EMPTY, mac: false, menu: None };

    fn run(list: &str, game: [u16; 4], files: &[(&str, Option<[u16; 4]>)], name: &str, env: &Env) -> (Report, Vec<(String, Status)>) {
        let r = scan(&Manifest::parse(list).unwrap(), &install(name, game, files), &[], env).unwrap();
        let v = r.rows.iter().map(|x| (x.name.clone(), x.status)).collect();
        (r, v)
    }

    fn verdicts(game: [u16; 4], files: &[(&str, Option<[u16; 4]>)], name: &str) -> (Report, Vec<(String, Status)>) { run(LIST, game, files, name, &NO_ENV) }

    #[test]
    fn versions() {
        assert!(cmp_ver("2.5", "2.5.0.0").is_eq() && cmp_ver("1.28.6.58207", "1.28.6").is_gt() && cmp_ver("1.9", "1.10").is_lt());
        assert_eq!(show([2, 5, 0, 0], 2), "2.5");
        assert_eq!(show([1, 31, 0, 0], 3), "1.31.0");
    }

    /// RED4ext's message naming the game patch it needs, as the dll holds it (UTF-16).
    pub fn red4ext_says(n: &str) -> Vec<u8> {
        format!("To use this version of RED4ext, ensure your game is updated to patch {n} or newer\0").encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn red4ext_for_a_later_patch() {
        // CDPR's "2.51" and both forms the exe's product version may take
        assert_eq!(["2.51", "2.5.1", "2.51.0", "2.5", "2.12a", "2.01"].map(patch), [[2, 5, 1], [2, 5, 1], [2, 5, 1], [2, 5, 0], [2, 1, 2], [2, 0, 1]]);
        assert!(too_new("2.1", "2.01") && !too_new("2.02", "2.1"));
        assert!(too_new("2.51", "2.5") && too_new("2.6", "2.51") && ![("2.51", "2.5.1"), ("2.51", "2.51"), ("2.5", "2.5"), ("2.51", "2.6")].iter().any(|(n, b)| too_new(n, b)));
        assert_eq!(needs_patch(&[&b"MZ\0"[..], &red4ext_says("2.51")].concat()).as_deref(), Some("2.51"));     // at an odd offset too
        assert_eq!(needs_patch(b"ensure your game is updated to patch 2.51 or newer"), None);                    // only RED4ext's UTF-16 message
        assert_eq!([needs_patch(&red4ext_says("%s")), needs_patch(&red4ext_says("2.6."))], [None, Some("2.6".into())]);
        for (game, red) in [([2, 5, 0, 0], true), ([2, 5, 1, 0], false), ([2, 51, 0, 0], false)] {
            let dir = install(&format!("r4-{}-{}", game[1], game[2]), game, &[("red4ext/RED4ext.dll", Some([1, 32, 0, 0]))]);
            let dll = dir.join("red4ext/RED4ext.dll");
            fs::write(&dll, [fs::read(&dll).unwrap(), red4ext_says("2.51")].concat()).unwrap();
            let r = scan(&Manifest::parse(LIST).unwrap(), &dir, &[], &NO_ENV).unwrap();
            let row = r.rows.iter().find(|x| x.name == "RED4ext").unwrap();
            assert_eq!((row.status == Status::Red, row.why.starts_with("This release is for game patch 2.51 or newer, so it won't start on game 2.5 ")), (red, red), "{game:?}: {}", row.why);
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn built_in_list_is_valid() { Manifest::parse(BUILT_IN).unwrap(); }

    #[test]
    fn says_when_crashes_cant_be_seen() {
        let (r, _) = verdicts([2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0]))], "no-acr");
        assert!(!r.crash_reporter && text(&r, "", "").contains("Crashes aren't shown") && text(&r, "", "").contains("/mods/34403"));
        let (r, _) = verdicts([2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("bin/x64/plugins/AdvancedCrashReporter.asi", None)], "acr");
        assert!(r.crash_reporter && !text(&r, "", "").contains("Crashes aren't shown"));
    }

    #[test]
    fn builds_are_shown_as_cdpr_names_them() {
        assert_eq!(["2.5.1", "2.5", "2.51", "2.0.1", "2.1.3", "2.6", "unknown", ""].map(cdpr), ["2.51", "2.5", "2.51", "2.01", "2.13", "2.6", "unknown", ""]);
    }

    #[test]
    fn key_skips_load_order_marks() {
        assert_eq!(key("archive/pc/mod/!JustTv.archive.xl"), key("r6/scripts/JustTv"), "a leading ! or # only sets load order");
        assert_eq!((key("archive/pc/mod/###-Glass Fix.archive"), key("archive/pc/mod/0_Base.archive"), key("r6/scripts/*.reds")), ("glass fix".into(), "0_base".into(), "*".into()));
        assert_eq!((key("archive/pc/mod/###.archive"), stem("r6/scripts/_Foo"), stem("r6/scripts/Foo")), ("###".into(), "_foo".into(), "foo".into()), "marks alone stay; the Net groups by stem");
    }

    #[test]
    fn confirmed_build() {
        let (r, v) = verdicts([2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("bin/x64/plugins/cyber_engine_tweaks.asi", Some([1, 38, 1, 0])),
                                             ("R6/Scripts/equipmentex/x.reds", None), ("archive/pc/mod/rain.archive", None), ("red4ext/plugins/Other/o.dll", None)], "ok");
        assert_eq!(r.build.as_deref(), Some("2.5"));
        assert!(r.banner.is_none() && r.last.is_none());
        assert_eq!(v, [("ArchiveXL".into(), Status::Red), ("Equipment-EX".into(), Status::Red), ("Rain".into(), Status::Red),
                       ("CET".into(), Status::Green), ("RED4ext".into(), Status::Green)]);
        assert!(r.rows[0].why.contains("Equipment-EX"), "missing ArchiveXL names who needs it");
        assert_eq!(r.rows[2].notes.len(), 1);
        assert_eq!(r.unlisted, ["Other"]);
    }

    #[test]
    fn old_framework_is_red() {
        let (_, v) = verdicts([2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 30, 0, 0])), ("red4ext/plugins/ArchiveXL/ArchiveXL.dll", Some([1, 28, 6, 0]))], "old");
        assert_eq!(v, [("ArchiveXL".into(), Status::Red), ("RED4ext".into(), Status::Red)]);
    }

    #[test]
    fn newer_game_than_list() {
        let (r, v) = verdicts([2, 6, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("bin/x64/plugins/cyber_engine_tweaks.asi", Some([1, 38, 1, 0]))], "new");
        let b = r.banner.unwrap().1;
        assert!(b.contains("newer than this compatibility list") && b.ends_with(" Red rows come from problems seen on earlier game builds."));
        assert_eq!(v, [("CET".into(), Status::Red), ("RED4ext".into(), Status::Gray)]);
    }

    #[test]
    fn draft_build_before_its_releases() {
        let draft = LIST.replace(r#"build = [{ game = "2.5", confirmed = true }]"#, r#"build = [{ game = "2.5", confirmed = true }, { game = "2.6" }]"#);
        let files = [("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("bin/x64/plugins/cyber_engine_tweaks.asi", Some([1, 38, 1, 0]))];
        let why = |r: &Report, n: &str| r.rows.iter().find(|x| x.name == n).map(|x| (x.status, x.why.clone())).unwrap();
        let (r, _) = run(&draft, [2, 6, 0, 0], &files, "draft", &NO_ENV);
        assert!(r.banner.as_ref().unwrap().1.contains("draft"));
        assert_eq!(why(&r, "CET"), (Status::Red, "Each release is built for one game build, and this list has none for 2.6 yet. Expect it to need an update.".into()));
        assert_eq!(why(&r, "RED4ext"), (Status::Gray, "Not confirmed for game 2.6 yet.".into()));
        let listed = draft.replace(r#"min = { "2.5" = "1.31.0" }"#, r#"min = { "2.5" = "1.31.0", "2.6" = "1.31.0" }"#);   // once a release is listed
        let (r, _) = run(&listed, [2, 6, 0, 0], &files, "draft2", &NO_ENV);
        assert!(why(&r, "RED4ext").1.starts_with("Matches the list for game 2.6"));
        let unlisted = LIST.replace(r#"min = { "2.5" = "1.38.0" }"#, "");   // a confirmed build that doesn't say which CET works on it
        let (r, _) = run(&unlisted, [2, 5, 0, 0], &files, "nomin", &NO_ENV);
        assert_eq!(why(&r, "CET").0, Status::Red);
    }

    #[test]
    fn mo2_folders_count_as_installed() {
        let game = install("mo2game", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0]))]);
        let m = install("mo2mod", [0; 4], &[("red4ext/plugins/ArchiveXL/ArchiveXL.dll", Some([1, 28, 6, 0]))]);
        let r = scan(&Manifest::parse(LIST).unwrap(), &game, &[m], &NO_ENV).unwrap();
        assert!(r.rows.iter().any(|x| x.name == "ArchiveXL" && x.status == Status::Green));
    }

    #[test]
    fn rejects_unsafe_or_broken_lists() {
        for bad in ["../../outside", r"..\\..\\outside", "/etc/passwd", "C:/Windows", "r6//x", "./r6"] {   // the raw one is ..\..\outside once TOML unescapes it
            assert!(Manifest::parse(&LIST.replace("r6/scripts/EquipmentEx", bad)).unwrap_err().contains("inside the game folder"), "{bad}");
        }
        assert!(Manifest::parse(&LIST.replace(r#"needs = ["RED4ext"]"#, r#"needs = ["Nope"]"#)).is_err());
        assert!(Manifest::parse(&LIST.replace("schema = 1", "schema = 1\nurl = \"https://example.com\"")).is_err());
        let pattern = |all: &str| format!("{LIST}\n[[pattern]]\nname = \"P\"\nall = [{all}]\ntext = \"t\"\nsource = \"s\"\ndate = \"d\"\n");
        assert!(Manifest::parse(&pattern(r#""archive/pc/mod/a*.archive""#)).is_ok());
        assert!(Manifest::parse(&pattern(r#""../a""#)).unwrap_err().contains("inside the game folder"));
        assert!(Manifest::parse(&pattern("")).is_err());
    }

    #[test]
    fn wildcards() {
        assert!(wild("###-Glass*.archive", "###-GlassFix.ARCHIVE") && wild("a*b*c", "aXbYc") && wild("abc", "ABC"));
        assert!(!wild("a*b", "ac") && !wild("abc", "abcd") && !wild("*x", "y"));
    }

    #[test]
    fn plugins_built_for_another_runtime() {
        assert_eq!(runtimes(&plugin([3, 0, 80, 51928]), [3, 0, 88, 46235]), [[3, 0, 80, 51928]]);
        assert!(runtimes(b"\x48\xB8\x03\x00\x00\x00\x26\x00\x00\x00 \x48\xB8\x03\x00\x00\x00\x00\x80\x01\x00", [3, 0, 88, 46235]).is_empty());
        let root = install("runtime", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("r6/scripts/EquipmentEx/x.reds", None)]);
        for (rel, rt) in [("red4ext/plugins/ArchiveXL/ArchiveXL.dll", [3, 0, 80, 51928]), ("red4ext/plugins/Fresh/f.dll", [3, 0, 88, 46235]),
                          ("red4ext/plugins/Stale/s.dll", [3, 0, 80, 51928])] {
            fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
            fs::write(root.join(rel), plugin(rt)).unwrap();
        }
        let r = scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap();
        let red: Vec<_> = r.rows.iter().filter(|x| x.status == Status::Red).map(|x| (x.name.as_str(), x.nexus_id)).collect();
        assert_eq!(red, [("ArchiveXL", Some(4198)), ("Equipment-EX", Some(6945)), ("Stale", None)]);
        assert!(r.rows[0].why.contains("older game version (exe 3.0.80.51928, yours is 3.0.88.46235)"), "{}", r.rows[0].why);
        assert_eq!(r.unlisted, ["Fresh"]);
    }

    #[test]
    fn loaders_runtime_and_wine() {
        let list = LIST.replace(r#"detect = ["red4ext/RED4ext.dll"]"#, "detect = [\"red4ext/RED4ext.dll\"]\nparts = [\"bin/x64/winmm.dll\"]")
            .replace("build_locked = true", "build_locked = true\nparts = [\"bin/x64/version.dll\"]\nvcredist = \"14.40.33810\"");
        let files = [("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("bin/x64/plugins/cyber_engine_tweaks.asi", Some([1, 38, 1, 0])),
                     ("bin/x64/version.dll", None), ("red4ext/plugins/ArchiveXL/ArchiveXL.dll", None)];
        let status = |env: &Env, files: &[(&str, Option<[u16; 4]>)], who: &str| {
            let (r, _) = run(&list, [2, 5, 0, 0], files, "loaders", env);
            r.rows.iter().find(|x| x.name == who).map(|x| (x.status, x.why.clone())).unwrap()
        };
        let (s, why) = status(&NO_ENV, &files, "RED4ext");
        assert_eq!(s, Status::Red);
        assert!(why.starts_with("bin/x64/winmm.dll is missing"), "{why}");
        assert!(status(&NO_ENV, &files, "ArchiveXL").1.contains("Needs RED4ext, which is likely to break"));
        let all = [&files[..], &[("bin/x64/winmm.dll", None)]].concat();
        assert_eq!(status(&NO_ENV, &all, "RED4ext").0, Status::Green);
        let old_vc = Env { vc: Some(Some("14.38.33135".into())), wine: None, ..NO_ENV };
        assert!(status(&old_vc, &all, "CET").1.contains("this PC has 14.38.33135"));
        assert!(status(&Env { vc: Some(None), wine: None, ..NO_ENV }, &all, "CET").1.contains("isn't installed"));
        assert_eq!(status(&Env { vc: Some(Some("14.42.34433".into())), wine: None, ..NO_ENV }, &all, "CET").0, Status::Green);
        let wine = |w: &[&str]| Env { vc: None, wine: Some(w.iter().map(std::string::ToString::to_string).collect()), ..NO_ENV };
        assert!(status(&wine(&["winmm"]), &all, "CET").1.contains("its own version.dll"));
        assert_eq!(status(&wine(&["winmm", "version"]), &all, "CET").0, Status::Green);
    }

    #[test]
    fn last_launch_logs() {
        let root = install("last", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("red4ext/plugins/ArchiveXL/ArchiveXL.dll", None),
                                                  ("red4ext/plugins/Gone/g.dll", None), ("red4ext/plugins/Old/o.dll", None),
                                                  ("archive/pc/mod/Edits.xl", None), ("archive/pc/mod/Edits.archive", None),
                                                  ("red4ext/plugins/EditsRuntime/resources/archives/Edits.xl", None),
                                                  ("archive/pc/mod/Garage_TEST10.archive", None), ("archive/pc/mod/Garage_TEST10.archive.xl", None),
                                                  ("red4ext/plugins/GarageRuntime/resources/archives/Garage.archive", None),
                                                  ("archive/pc/mod/###-Glass Fix.archive", None), ("archive/pc/mod/Old Glass.archive", None)]);
        let logs = root.join("red4ext/logs");
        fs::create_dir_all(&logs).unwrap();
        let p = "D:\\Games\\Cyberpunk 2077\\red4ext\\plugins";
        fs::write(logs.join("red4ext-2026-11-04-03-05-54.log"), format!(
            "[2026-11-04 03:05:54.374] [info    ] [ 1] [RED4ext] File version: 3.0.88.46235\n\
             [2026-11-04 03:05:55.900] [info    ] [ 1] [RED4ext] Loading plugin from '{p}\\Old\\o.dll'...\n\
             [2026-11-04 03:06:08.367] [warning ] [ 1] [RED4ext] Old Plugin (version: 1.0.0) is incompatible with the current patch. The requested runtime of the plugin is 3.0.80.51928\n\
             [2026-11-04 03:06:08.400] [info    ] [ 1] [RED4ext] Loading plugin from '{p}\\Moved\\m.dll'...\n\
             [2026-11-04 03:06:08.401] [warning ] [ 1] [RED4ext] Moved (version: 2.0.0) is incompatible with the current patch. The requested runtime of the plugin is 3.0.80.51928\n\
             [2026-11-04 03:08:04.551] [error   ] [ 1] [RED4ext] Crash report\n[2026-11-04 03:08:04.551] [error   ] [ 1] [RED4ext] ------------\n\
             [2026-11-04 03:08:04.551] [error   ] [ 1] [RED4ext] File: E:\\src\\engineWatchdog.cpp\n[2026-11-04 03:08:04.551] [error   ] [ 1] [RED4ext] Line: 224\n\
             [2026-11-04 03:08:04.551] [error   ] [ 1] [RED4ext] Message: Watchdog timeout! (120 seconds)\n")).unwrap();
        fs::write(logs.join("red4ext-2026-11-03-20-00-00.log"), "[RED4ext] File version: 3.0.88.46235\n").unwrap();
        fs::write(logs.join("glassfixnative-2026-11-04-03-06-07.log"), "[2026-11-04 03:06:07.036] [error   ] [ 1] [GlassFixNative] Glass Fix 1.x is still installed.\n\
            [2026-11-04 03:06:07.036] [info    ] [ 1] [GlassFixNative] fine\n\
            [2026-11-04 03:06:07.036] [error   ] [ 1] [GlassFixNative] Glass Fix 1.x is still installed (D:\\Games\\Cyberpunk 2077\\archive\\pc\\mod\\###-Glass Fix.archive). Delete it: it bakes glass into meshes.\n\
            [2026-11-04 03:06:07.036] [error   ] [ 1] [GlassFixNative] An outdated copy is at archive/pc/mod/Old Glass.archive and must go.\n").unwrap();
        // files a mod's log says are in its way: a whole mod entry, and one inside another mod's folder
        let in_way = |w: &str, f: &str, p: &str| fs::write(logs.join(format!("{}-2026-11-04-03-06-08.log", w.to_lowercase())),
            format!("[2026-11-04 03:06:08.384] [error   ] [ 1] [{w}] {f} disabled: Conflicting older Garage component: {p}\n")).unwrap();
        in_way("AmbienceRuntime", "GL Ambience", "archive/pc/mod/Garage_TEST10.archive");
        in_way("GarageRuntime", "GL Garage", "red4ext/plugins/GarageRuntime/resources/archives/Garage.archive");
        let other = ["Conflicting older ArchiveXL: red4ext/plugins/ArchiveXL/ArchiveXL.dll", "Conflicting older component: archive/pc/mod/Missing.archive",
                     "Can't read the folder archive/pc/mod/Garage_TEST10.archive.xl"];      // a framework, not installed, nothing in the way
        fs::write(logs.join("otherruntime-2026-11-04-03-06-09.log"), other.map(|m| format!("[2026-11-04 03:06:09.000] [error   ] [ 1] [OtherRuntime] {m}\n")).concat()).unwrap();
        fs::write(logs.join("oldmod-2026-11-03-20-00-01.log"), "[x] [error] [OldMod] from an earlier launch\n").unwrap();
        let axl = (1..=4).map(|i| format!("[2026-11-04 03:10:46.000] [37264] [error] [ResourceManager] Resource {i} is missing.\n")).collect::<String>();
        let world = |xl: &str, what: &str| format!("[2026-11-04 03:10:47.000] [37264] [error] [WorldStreaming] {xl}: The target {what}, but the mod expects 1383.\n");
        let edits = [world("Edits.xl", "node #15 has type worldCookedStaticMeshNode"), world("Edits.xl", "node #15 has type worldCookedStaticMeshNode"),
                     world("Edits.xl", "sector has 1386 node(s)"), world("Elsewhere.xl", "sector has 9 node(s)")].concat();
        fs::write(root.join("red4ext/plugins/ArchiveXL/ArchiveXL-2026-11-04-03-10-45.log"), format!("[2026-11-04 03:10:45.789] [37264] [error] Can't patch.\n{axl}{edits}")).unwrap();
        let reports = root.join("bin/x64/plugins/AdvancedCrashReporter/reports");
        fs::create_dir_all(&reports).unwrap();
        fs::write(reports.join("20261104-030610-crash-tid1-01.txt"), "# REPORT\nGame version   : 2.5 (3.0.88.46235, built 2026-10-19)\nVerdict        : Likely culprit: ArchiveXL\n\n\
            Mod hooks on the call path (NOT running):\n  HookMod.dll                   [MOD-RED4EXT ] frame #11\n    in red4ext/plugins/HookMod\n\
              RED4ext.dll                    [LOADER      ] frame #30\n  -> These intercept an engine function [further up]\n\n\
            Mods present on OTHER threads (NOT evidence):\n  audioware.dll                  [MOD-RED4EXT ] 35 threads\n").unwrap();
        fs::write(reports.join("20261103-200000-crash-tid1-01.txt"), "Game version   : 2.5 (3.0.88.46235)\nVerdict        : Likely culprit: Older\n").unwrap();
        fs::write(reports.join("20261104-030700-hang-tid1-01.txt"), "Game version   : 2.5 (3.0.88.46235)\nVerdict        : Unknown culprit\n\n# PRIMARY STACK\n\
            ====\nThread 1  GameThread\n     [05] 0x00007FFADCA1DE5F  USER32.dll  +0x5DE5F  (MessageBoxTimeoutW+0x18F)  [SYSTEM]\n").unwrap();   // only redscript's error box
        let r = scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap();
        let l = r.last.as_ref().unwrap();
        assert_eq!(l.when, "2026-11-04 03:05");
        assert_eq!(l.refused.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
                   ["Old Plugin", "Edits", "Garage_TEST10.archive", "Garage.archive (in GarageRuntime)", "###-Glass Fix.archive", "Old Glass.archive"], "a plugin no longer installed is left out");
        let e = |w: &str, m: &str| (w.to_string(), m.to_string());
        assert_eq!(l.errors, [e("RED4ext", "The game's crash report says: Watchdog timeout! (120 seconds)"), e("GlassFixNative", "Glass Fix 1.x is still installed."),
                              e("OtherRuntime", other[0]), e("OtherRuntime", other[1]), e("OtherRuntime", other[2]),
                              e("ArchiveXL", "Can't patch."), e("ArchiveXL", "[ResourceManager] Resource 1 is missing."), e("ArchiveXL", "[ResourceManager] Resource 2 is missing."),
                              e("ArchiveXL", "...and 2 more in its log."), e("ArchiveXL", "Elsewhere.xl's world edits no longer fit the map in 1 place.")]);
        let (c, report) = l.crash.as_ref().unwrap();
        assert!(c.contains("crashed") && c.contains("Likely culprit: ArchiveXL.") && report.ends_with("20261104-030610-crash-tid1-01.txt"), "{c} {report}");
        assert!(c.ends_with("Also hooked in on the call path: HookMod. ArchiveXL itself matches the list for game 2.5, so a mod that uses it is the likelier cause."), "{c}");
        let old = r.rows.iter().find(|x| x.name == "Old Plugin").unwrap();
        assert!(old.status == Status::Red && old.nexus_id.is_none() && old.why.contains("last launch (2026-11-04 03:05)") && old.why.contains("an older game"));
        let ed = r.rows.iter().find(|x| x.name == "Edits").unwrap();
        assert!(ed.status == Status::Red && ed.why.contains("ArchiveXL skipped its world edits in 2 places"), "{}", ed.why);
        assert_eq!(ed.remove, [("archive/pc/mod/Edits.xl".to_string(), Part::Own), ("archive/pc/mod/Edits.archive".into(), Part::Kin)]);
        assert!(ed.why.ends_with("Another copy is in red4ext/plugins/EditsRuntime/resources/archives/Edits.xl: if it's left from an older version, \
                                  move it out by hand first and launch again, as it may be the one that no longer fits."), "{}", ed.why);
        let row = |n: &str| r.rows.iter().find(|x| x.name == n).unwrap();
        let t10 = row("Garage_TEST10.archive");
        assert_eq!(t10.why, "AmbienceRuntime's log at your last launch (2026-11-04 03:05): \"GL Ambience disabled: Conflicting older Garage component: \
                             archive/pc/mod/Garage_TEST10.archive\" If it's left from an older version, back it up and remove it.");
        assert!(t10.status == Status::Red && t10.remove == [("archive/pc/mod/Garage_TEST10.archive".to_string(), Part::Own), ("archive/pc/mod/Garage_TEST10.archive.xl".into(), Part::Kin)]);
        let inner = row("Garage.archive (in GarageRuntime)");
        assert!(inner.status == Status::Red && inner.remove.is_empty() && inner.why.ends_with("It's in GarageRuntime's folder, and Back up and remove only takes whole mods: \
                 if it's left from an older version, move red4ext/plugins/GarageRuntime/resources/archives/Garage.archive out by hand and keep a copy."), "{}", inner.why);
        assert_eq!(row("###-Glass Fix.archive").remove, [("archive/pc/mod/###-Glass Fix.archive".to_string(), Part::Own)]);
        assert!(row("Old Glass.archive").why.starts_with("GlassFixNative's log at your last launch (2026-11-04 03:05): \"An outdated copy is at archive/pc/mod/Old Glass.archive"));
        assert!(!r.unlisted.contains(&"Old".to_string()) && r.unlisted.contains(&"Gone".to_string()));

        let o = root.join("red4ext/plugins/Old/o.dll");                    // updated or removed since that launch: no longer reported
        for l in ["red4ext-2026-11-04-03-05-54.log", "ambienceruntime-2026-11-04-03-06-08.log"] {
            fs::File::options().write(true).open(logs.join(l)).unwrap().set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
        }
        fs::write(&o, b"MZ new").unwrap();
        fs::write(root.join("archive/pc/mod/Garage_TEST10.archive"), b"new").unwrap();
        fs::remove_file(root.join("archive/pc/mod/Old Glass.archive")).unwrap();
        assert_eq!(scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap().last.unwrap().refused.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
                   ["Edits", "Garage.archive (in GarageRuntime)", "###-Glass Fix.archive"]);
        fs::remove_file(reports.join("20261104-030610-crash-tid1-01.txt")).unwrap();   // the error box alone is no freeze
        assert!(scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap().last.unwrap().crash.is_none());

        let other = install("last-other", [2, 5, 0, 0], &[]);                  // a log from another game exe is ignored
        fs::create_dir_all(other.join("red4ext/logs")).unwrap();
        fs::write(other.join("red4ext/logs/red4ext-2026-11-04-03-05-54.log"), "[RED4ext] File version: 3.0.80.51928\n").unwrap();
        assert!(scan(&Manifest::parse(LIST).unwrap(), &other, &[], &NO_ENV).unwrap().last.is_none());
    }

    #[test]
    fn closed_over_a_script() {
        let root = install("closed", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("red4ext/plugins/Scope/Scope.dll", None), ("r6/scripts/Scope.reds", None),
                                                    ("r6/scripts/Scope/new.reds", None), ("archive/pc/mod/Scope.xl", None),
                                                    ("r6/scripts/Gadget/a.reds", None), ("red4ext/plugins/Gadget/g.dll", None),
                                                    ("archive/pc/mod/Blur.archive", None), ("archive/pc/mod/Blur.archive.xl", None), ("red4ext/plugins/Blur/b.dll", None)]);
        let logs = root.join("red4ext/logs");
        fs::create_dir_all(&logs).unwrap();
        let line = |m: &str| format!("[2026-11-04 11:37:24.387] [error   ] [ 1] [RED4ext] Script validation error: {m}\n");
        let g = "F:\\Games\\Cyberpunk 2077\\r6\\scripts";
        fs::write(logs.join("red4ext-2026-11-04-11-37-04.log"), ["[RED4ext] File version: 3.0.88.46235\n".to_string(),
            line(&format!("Missing native global function 'Scope.Crumb' at {g}\\Scope.reds:3")), line(&format!("Missing native global function 'Scope.Trace' at {g}\\Scope.reds:5")),
            line(&format!("Missing native class 'Gadget.Native' at {g}\\Gadget\\a.reds:12")), line("Missing native global function 'Gone.X' at r6/scripts/Gone.reds:1")].concat()).unwrap();
        fs::write(logs.join("blur-2026-11-04-11-37-10.log"), "[2026-11-04 11:37:10.000] [error   ] [ 1] [Blur] Blur 1.x is still installed: archive/pc/mod/Blur.archive\n").unwrap();
        let r = scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap();
        let row = |n: &str| r.rows.iter().find(|x| x.name == n).unwrap();
        let scope = row("Scope.reds");
        assert_eq!(scope.why, "At your last launch (2026-11-04 11:37), RED4ext closed the game over Scope.reds: \"Missing native global function 'Scope.Crumb'\" and 1 more. \
                               No loaded plugin provides it, so it's likely left from an older version of a plugin: back it up and remove it.");
        assert_eq!(scope.remove, [("r6/scripts/Scope.reds".to_string(), Part::Own)], "never the plugin or a folder of the same name, nor files elsewhere");
        assert_eq!(row("Gadget").remove, [("r6/scripts/Gadget".to_string(), Part::Own), ("red4ext/plugins/Gadget".into(), Part::Kin)]);
        assert!(row("Gadget").why.contains("over a.reds: \"Missing native class 'Gadget.Native'\". The plugin it needs is missing"), "{}", row("Gadget").why);
        assert_eq!(row("Blur.archive").remove, [("archive/pc/mod/Blur.archive".to_string(), Part::Own), ("archive/pc/mod/Blur.archive.xl".into(), Part::Kin)]);
        let errors = &r.last.as_ref().unwrap().errors;
        assert_eq!(errors[0], ("RED4ext".to_string(), "Closed the game at startup: Scope.reds and Gadget need native code that no loaded plugin provides.".to_string()));
        assert!(errors.iter().any(|(_, m)| m.ends_with("at r6/scripts/Gone.reds:1")), "a script that's gone stays a log line: {errors:?}");
    }

    #[test]
    fn ran_out_of_memory() {
        let root = install("oom", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("red4ext/plugins/ArchiveXL/ArchiveXL.dll", None)]);
        let logs = root.join("red4ext/logs");
        fs::create_dir_all(&logs).unwrap();
        let log = |m: &str| fs::write(logs.join("red4ext-2026-11-04-11-51-43.log"), format!("[2026-11-04 11:51:43.000] [info    ] [ 1] [RED4ext] File version: 3.0.88.46235\n\
            [2026-11-04 11:57:16.724] [error   ] [ 1] [RED4ext] Crash report\n[2026-11-04 11:57:16.724] [error   ] [ 1] [RED4ext] Message: {m}\n")).unwrap();
        log("Out of Memory! Failed to allocate 33554432 bytes with alignment 1 from pool 'PoolResource' using 'DefaultAllocator'");
        let last = || { let l = scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap().last.unwrap(); (l.crash.map(|c| c.0), l.memory) };
        let (c, p) = scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap().last.unwrap().crash.unwrap();   // no crash reporter: RED4ext's log says it
        assert_eq!(c, format!("Your last launch crashed because the game ran out of memory: {FREE}."));
        assert!(p.ends_with("red4ext-2026-11-04-11-51-43.log"), "{p}");
        let reports = root.join("bin/x64/plugins/AdvancedCrashReporter/reports");
        fs::create_dir_all(reports.join("watch")).unwrap();
        let report = |file: &str, at: &str, commit: &str, game: &str, near: bool| fs::write(reports.join(file), format!("Game version   : 2.5 (3.0.88.46235, built 2026-10-19)\n\
            Generated     : 2026-11-04 {at}.040\nVerdict        : Likely culprit: ArchiveXL\n\n# PC CONFIGURATION\n====\nAt the time of this report:\n  RAM in use     : 27.5 GB of 31.8 GB (86%)\n  \
            Commit charge  : {commit} (RAM + page file){}\n  Game process   : {game} committed, 10.1 GB in RAM (peak 10.8 GB)\n",
            if near { "   <== NEAR THE LIMIT: past it, memory requests fail and the game crashes" } else { "" })).unwrap();
        let crash = |commit, near| report("20261104-115718-crash-tid1-02.txt", "11:57:18", commit, "16.3 GB", near);
        crash("47.1 GB of 47.4 GB", true);
        assert_eq!(last(), (Some(format!("Your last launch crashed because the game ran out of memory (47.1 GB of 47.4 GB committed, 16.3 GB of it by the game): {FREE}. \
                                          Advanced Crash Reporter's verdict (Likely culprit: ArchiveXL) likely doesn't apply.")), None), "and no note that a mod using ArchiveXL is likelier");
        log("Watchdog timeout! (120 seconds)");                  // nearly full, but no allocation failed
        assert_eq!(last(), (Some("Your last launch crashed. Advanced Crash Reporter's verdict: Likely culprit: ArchiveXL. \
                                  ArchiveXL itself matches the list for game 2.5, so a mod that uses it is the likelier cause.".into()),
                            Some(format!("Memory was nearly full when it crashed (47.1 GB of 47.4 GB committed, 16.3 GB of it by the game), \
                                          and running out can crash the game or cut its sound: {FREE}."))));
        crash("31.5 GB of 36.5 GB", false);
        assert!(last().1.is_none());
        fs::remove_file(reports.join("20261104-115718-crash-tid1-02.txt")).unwrap();   // no crash: the newest snapshot of this launch
        report("watch/watch-06.txt", "11:50:00", "52.5 GB of 53.7 GB", "22.4 GB", true);
        assert_eq!(last(), (None, None), "a snapshot from an earlier launch");
        report("watch/watch-07.txt", "12:11:46", "52.5 GB of 53.7 GB", "22.4 GB", true);
        assert_eq!(last().1.unwrap(), format!("Memory was nearly full just before the game closed (52.5 GB of 53.7 GB committed, 22.4 GB of it by the game), \
                                               and running out can crash the game or cut its sound: {FREE}."));
    }

    #[test]
    fn named_after_the_character() {
        for (f, yes) in [("!!00_Misty_Goth_Redesign.archive", true), ("misty_explicit.xl", true), ("TheMistyMod", true), ("MISTY.archive", true), ("Mistyfied.archive", false), ("Hmisty.reds", false)] {
            assert_eq!(after(f, "misty"), yes, "{f}");
        }
        let root = install("misty", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("archive/pc/mod/!!00_Misty_Goth_Redesign.archive", None),
                                                   ("archive/pc/mod/misty_explicit.xl", None), ("archive/pc/mod/Mistyfied.archive", None),
                                                   ("archive/pc/mod/Citizen Variety.archive", None), ("r6/scripts/Allies/Characters/MistyModule.reds", None)]);
        let m = install("misty-MO2 Misty Hair", [0; 4], &[("archive/pc/mod/MistyHair.archive", None)]);
        fs::create_dir_all(root.join("red4ext/logs")).unwrap();
        fs::write(root.join("red4ext/logs/red4ext-2026-11-04-12-20-11.log"), "[RED4ext] File version: 3.0.88.46235\n").unwrap();
        let reports = root.join("bin/x64/plugins/AdvancedCrashReporter/reports");
        fs::create_dir_all(&reports).unwrap();
        let lead = |objs: &str| {
            fs::write(reports.join("20261104-123248-crash-tid1-01.txt"), format!("Game version   : 2.5 (3.0.88.46235, built 2026-10-19)\n\
                Verdict        : Possible culprit: mods not yet updated for game 2.5\nTechnical      : redDispatcher4 faulted in Cyberpunk2077.exe [GAME-EXE]; \
                no mod code executing; objects: {objs}; REDscope-internal logged a warning 0.021s before\n")).unwrap();
            scan(&Manifest::parse(LIST).unwrap(), &root, std::slice::from_ref(&m), &NO_ENV).unwrap().last.unwrap().lead
        };
        assert_eq!(lead("animRig, NPCPuppet misty.ent, NPCPuppet citizen__ep1_tenant_ma.ent, worldAnimationSystem").unwrap(), format!(
            "The crash report names misty.ent, so try without the mods named after Misty first: !!00_Misty_Goth_Redesign.archive, misty_explicit.xl \
             and MistyHair.archive (in {}).", m.file_name().unwrap().to_string_lossy()), "not one in another mod's folder");
        assert!(lead("animRig, NPCPuppet citizen__ep1_tenant_ma.ent").is_none(), "a passer-by");
    }

    #[test]
    fn crash_reporter_culprit() {
        let root = install("culprit", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("red4ext/plugins/ArchiveXL/ArchiveXL.dll", None),
            ("red4ext/plugins/BlurBegone/BlurBegoneNative.dll", None), ("r6/scripts/BlurBegone/b.reds", None), ("red4ext/plugins/Other/o.dll", None),
            ("bin/x64/plugins/Hook.asi", None), ("bin/x64/plugins/AdvancedCrashReporter.asi", None)]);
        let (acr, moved) = (root.join("bin/x64/plugins/AdvancedCrashReporter"), root.join("Crashes"));
        for d in [acr.join("reports"), moved.clone()] { fs::create_dir_all(d).unwrap() }
        // no RED4ext log: Advanced Crash Reporter's own log dates the launch
        fs::write(acr.join("AdvancedCrashReporter.log"), "[2026-11-04 03:25:00.001] [  0.001s] [INFO ] exception handler installed\n\
            [2026-11-04 03:25:02.000] [  2.169s] [INFO ] module #000 loaded: Cyberpunk2077.exe                [GAME-EXE    ] gap=0.000s v3.0.88.46235\n").unwrap();
        let crash = |dir: &Path, verdict: &str, running: &str| fs::write(dir.join("20261104-033004-crash-tid1-02.txt"), format!(
            "Game version   : 2.5 (3.0.88.46235, built 2026-10-19)\nVerdict        : {verdict}\n\n====\n# MOD INVOLVEMENT\n====\n\
             Mod code RUNNING on the analyzed thread:\n{running}  -> The strongest evidence there is: this mod's own code was executing when it\n     happened.\n\n\
             Mod hooks on the call path (NOT running):\n  none\n\nMods present on OTHER threads (NOT evidence):\n  o.dll                          [MOD-RED4EXT ] 2 threads\n\
                 in red4ext/plugins/Other\n\n====\n# PRIMARY STACK\n")).unwrap();
        let blur = "  BlurBegoneNative.dll           [MOD-RED4EXT ] frame #32\n    RED4ext plugin \"BlurBegoneNative\" 2.6.0 by CyanideX, in red4ext/plugins/BlurBegone\n";
        let rows = || { let r = scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap(); (r.rows.iter().filter(|x| x.status == Status::Red).map(|x| x.name.clone()).collect::<Vec<_>>(), r) };
        crash(&acr.join("reports"), "Likely culprit: BlurBegone", blur);
        let (red, r) = rows();
        let (l, b) = (r.last.as_ref().unwrap(), r.rows.iter().find(|x| x.name == "BlurBegone").unwrap());
        assert!(l.when == "2026-11-04 03:25" && l.report.as_ref().is_some_and(|p| p.ends_with("reports/20261104-033004-crash-tid1-02.txt")) && red == ["BlurBegone"], "{red:?}");
        assert_eq!(b.why, "Likely culprit of your last launch's crash (2026-11-04 03:25), says Advanced Crash Reporter: its own code was running then. \
                           Update it, or back it up and remove it.");
        assert!(b.version.as_deref() == Some("2.6.0") && b.remove == [("red4ext/plugins/BlurBegone".to_string(), Part::Own), ("r6/scripts/BlurBegone".into(), Part::Kin)]);
        assert!(!r.unlisted.contains(&"BlurBegone".to_string()));
        crash(&acr.join("reports"), "Strong culprit: Hook", "  Hook.asi                       [MOD-ASI     ] frame #3\n");
        let (red, r) = rows();
        assert!(red == ["Hook.asi"] && r.rows[0].why.starts_with("Strong culprit of your last launch's crash") && r.rows[0].remove == [("bin/x64/plugins/Hook.asi".to_string(), Part::Own)], "{red:?}");
        // not a possible culprit, a framework, a mod on another thread, or a mod changed since
        for (v, running) in [("Possible culprit: BlurBegone", blur), ("Likely culprit: ArchiveXL", "  ArchiveXL.dll  [MOD-RED4EXT ] frame #0\n    in red4ext/plugins/ArchiveXL\n"),
                             ("Likely culprit: Other", "  none\n")] {
            crash(&acr.join("reports"), v, running);
            assert!(rows().0.is_empty(), "{v}");
        }
        crash(&acr.join("reports"), "Likely culprit: BlurBegone", blur);
        fs::File::options().write(true).open(acr.join("reports/20261104-033004-crash-tid1-02.txt")).unwrap().set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
        assert!(rows().0.is_empty(), "updated after the crash");

        // reports moved by config.ini's output_dir
        fs::remove_file(acr.join("reports/20261104-033004-crash-tid1-02.txt")).unwrap();
        crash(&moved, "Likely culprit: BlurBegone", blur);
        assert!(rows().1.last.unwrap().crash.is_none());
        fs::write(acr.join("config.ini"), format!("[general]\n; output_dir = elsewhere\noutput_dir = {}\n", moved.display())).unwrap();
        let (red, r) = rows();
        assert!(red == ["BlurBegone"] && r.last.unwrap().report.is_some_and(|p| p.starts_with(&moved)));

        // the game ran out of memory: the verdict likely doesn't apply, and neither does the culprit
        fs::create_dir_all(root.join("red4ext/logs")).unwrap();
        fs::write(root.join("red4ext/logs/red4ext-2026-11-04-03-25-01.log"), "[2026-11-04 03:25:01.000] [info    ] [ 1] [RED4ext] File version: 3.0.88.46235\n\
            [2026-11-04 03:30:03.000] [error   ] [ 1] [RED4ext] Crash report\n[2026-11-04 03:30:03.000] [error   ] [ 1] [RED4ext] Message: Out of Memory!\n").unwrap();
        let (red, r) = rows();
        assert!(red.is_empty() && r.last.unwrap().crash.unwrap().0.contains("ran out of memory"));
    }

    #[test]
    fn never_offers_a_framework_or_a_wildcard() {
        let root = install("never", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("red4ext/plugins/ArchiveXL/ArchiveXL.dll", None),
            ("r6/scripts/ArchiveXL/x.reds", None), ("red4ext/plugins/Codeware/Codeware.dll", None), ("r6/scripts/Codeware/c.reds", None), ("r6/scripts/Other/o.reds", None)]);
        fs::create_dir_all(root.join("red4ext/logs")).unwrap();
        fs::write(root.join("red4ext/logs/red4ext-2026-11-04-03-27-39.log"), "[RED4ext] File version: 3.0.88.46235\n").unwrap();
        fs::create_dir_all(root.join("r6/logs")).unwrap();
        let e = |m: &str| format!("[ERROR - Wed, 4 Nov 2026 03:28:29 -0500] [UNRESOLVED_TYPE] At D:\\Games\\Cyberpunk 2077\\r6\\scripts\\{m}\\a.reds:3:1:\n\
            let x: T;\n^^^^^^\nunresolved type 'T'\n\n");
        fs::write(root.join("r6/logs/redscript_rCURRENT.log"), [e("ArchiveXL"), e("Codeware"), e("*")].concat()).unwrap();
        // LIST leaves Codeware out, as a newer list next to the app might: the built-in list still protects it
        let r = scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap();
        for n in ["ArchiveXL", "Codeware", "*"] { assert!(r.rows.iter().any(|x| x.name == n && x.status == Status::Red), "{n}") }
        let offered: Vec<&String> = r.rows.iter().flat_map(|x| &x.remove).map(|(p, _)| p).collect();
        assert!(offered.is_empty(), "{offered:?}");
    }

    #[test]
    fn redscript_errors() {
        let mods = ["ScriptMod", "Fine", "Addon", "Twice", "Ext"].map(|m| format!("r6/scripts/{m}/a.reds"));
        let files: Vec<(&str, Option<[u16; 4]>)> = [("red4ext/RED4ext.dll", Some([1, 31, 0, 0]))].into_iter().chain(mods.iter().map(|m| (m.as_str(), None))).collect();
        let root = install("redscript", [2, 5, 0, 0], &files);
        fs::create_dir_all(root.join("red4ext/logs")).unwrap();
        fs::write(root.join("red4ext/logs/red4ext-2026-11-04-03-27-39.log"), "[RED4ext] File version: 3.0.88.46235\n").unwrap();
        fs::create_dir_all(root.join("r6/logs")).unwrap();
        let e = |code: &str, m: &str, file: &str, msg: &str| format!("[ERROR - Wed, 4 Nov 2026 03:28:29 -0500] [{code}] At D:\\Games\\Cyberpunk 2077\\r6\\scripts\\{m}\\{file}:3:1:\n\
            @wrapMethod(X)\n^^^^^^^^^^^^^^\n{msg}\n\n");
        let err = |m: &str, msg: &str| e("UNRESOLVED_METHOD", m, "x.reds", msg);
        let log = format!("[INFO - Wed, 4 Nov 2026 03:28:26 -0500] Compiling files in D:\\Games\\Cyberpunk 2077\\r6\\scripts:\nScriptMod\\a.reds\n{}",
            [err("ScriptMod", "no method with this name exists on the target type"), err("ScriptMod", "another"), err("Removed", "gone since"),
             e("UNRESOLVED_IMPORT", "Addon", "a.reds", "module 'Lib.Core' has no members or does not exist"), e("UNRESOLVED_IMPORT", "Addon", "a.reds", "module 'Lib.Core.Json' has no members or does not exist"),
             e("UNRESOLVED_REF", "Addon", "a.reds", "unresolved reference 'LibThing'"),
             e("SYM_REDEFINITION", "Twice", "Twice.Json_1.reds", "the name of this type conflicts with a type defined at 'D:\\Games\\Cyberpunk 2077\\r6\\scripts\\Twice\\Twice.Json.reds:7:1'"),
             e("SYM_REDEFINITION", "Fine", "a.reds", "the name of this type conflicts with a type defined at 'D:\\Games\\Cyberpunk 2077\\r6\\scripts\\Rival\\types.reds:2:1'"),
             e("UNRESOLVED_TYPE", "Ext", "a.reds", "unresolved type 'TagEvent'"), e("UNRESOLVED_REF", "Ext", "a.reds", "unresolved reference 'ExtConfig'"),
             e("UNRESOLVED_REF", "Ext", "a.reds", "unresolved reference 'ExtConfig'"), e("UNRESOLVED_MEMBER", "Ext", "a.reds", "member 'changed' not found on 'IScriptable'")].concat());
        fs::write(root.join("r6/logs/redscript_rCURRENT.log"), &log).unwrap();
        let r = scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap();
        assert_eq!(r.last.as_ref().unwrap().errors, [("redscript".to_string(), "Couldn't compile 5 mods, so no script mod ran.".to_string())]);
        let why = |n: &str| r.rows.iter().find(|x| x.name == n).map(|x| { assert!(x.status == Status::Red && x.nexus_id.is_none()); x.why.as_str() }).unwrap();
        assert!(why("ScriptMod").ends_with("2 errors such as \"no method with this name exists on the target type\": it likely needs an update for this game version."), "{}", why("ScriptMod"));
        assert!(why("Addon").contains("It builds on Lib.Core, which no installed mod provides"), "{}", why("Addon"));
        assert!(why("Twice").contains("installed twice (Twice.Json_1.reds repeats Twice.Json.reds)"), "{}", why("Twice"));
        assert!(why("Ext").contains("2 names that nothing installed defines, such as ExtConfig and TagEvent: a mod it needs is missing"), "{}", why("Ext"));
        assert!(why("Fine").contains("It and Rival both define the same name (a.reds; types.reds), so they can't be installed together"), "{}", why("Fine"));
        assert!(!r.rows.iter().any(|x| x.name == "Removed"));
        let pre = [("SYM_REDEFINITION", "a.reds", "the name of this type conflicts with a type defined in pre-compiled scripts")];
        assert!(cause("Old", &pre).starts_with("It defines a type the game's own scripts already have (a.reds)"));
        assert!(cause("Old", &[("SYM_REDEFINITION", "a.reds", "symbol with this name is already defined")]).starts_with("It defines a name something else installed defines too"));
        let loose = [("SYM_REDEFINITION", "entBuilder.reds", "the name of this type conflicts with a type defined at 'F:\\Cyberpunk 2077\\r6\\scripts\\entBuilder.reds:1:1'")];
        assert!(cause("WorldBuilder", &loose).starts_with("Part of it is installed twice (entBuilder.reds repeats r6/scripts/entBuilder.reds)"), "a loose copy of its own file, named where it is");
        fs::write(root.join("r6/logs/redscript_rCURRENT.log"), log.replace("03:28:", "02:28:")).unwrap();   // from before that launch
        assert!(scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap().last.unwrap().errors.is_empty());
        assert_eq!(redscript_stamp("[WARN - Sat, 31 Oct 2026 23:59:01 +0100] x"), Some("20261031235901".into()));
        assert_eq!(redscript_stamp("[ERROR] no date"), None);
    }

    #[test]
    fn missing_imports() {
        let root = install("imports", [2, 5, 0, 0], &[]);
        let put = |rel: &str, t: &str| { let p = root.join(rel); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(p, t).unwrap() };
        put("r6/scripts/Lib/core.reds", "module Lib.Core\npublic class Thing {}");
        put("red4ext/plugins/Codeware/Scripts/ui.reds", "module Codeware.UI");
        put("r6/scripts/Addon/a.reds", "module Addon\nimport Lib.*\nimport Lib.Core.Thing\nimport Codeware.UI.*");
        put("r6/scripts/Orphan/a.reds", "module Orphan\n// import Comment.*\nimport Gone.*\nimport Gone.Npc.*\n");
        put("r6/scripts/Orphan/b.reds", "import Other.Thing\nlet s = \"import Quoted.*\";");
        put("r6/scripts/Optional.reds", "@if(ModuleExists(\"Gone\"))\nimport Gone.*");
        put("red4ext/plugins/Stray/x.reds", "import Nowhere.*");
        let red = || scan(&Manifest::parse(LIST).unwrap(), &root, &[], &NO_ENV).unwrap().rows.into_iter().filter(|r| r.status == Status::Red).collect::<Vec<_>>();
        let r = red();
        assert_eq!(r.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["Orphan"]);
        assert!(r[0].why.contains("It builds on Gone and Other.Thing, which no installed mod provides"), "{}", r[0].why);
        assert_eq!(r[0].remove, [("r6/scripts/Orphan".to_string(), Part::Own)]);
        put("r6/scripts/Gone/n.reds", "module Gone.Npc");
        assert!(red()[0].why.contains("It builds on Other.Thing,"));
        put("r6/scripts/Other/t.reds", "module Other\npublic class Thing {}");
        assert!(red().is_empty());
        // a version marker the installed core doesn't declare yet: the core itself being there isn't enough
        put("r6/scripts/Core/c.reds", "module Core\npublic class Hub {}");
        put("r6/scripts/Core/m.reds", "module Core.Api1_2_0");
        put("r6/scripts/Fits/f.reds", "import Core.Api1_2_0.*");
        put("r6/scripts/Newer/n.reds", "import Core.Api1_3_0.*\nimport Core.*");
        let r = red();
        assert_eq!(r.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["Newer"]);
        assert!(r[0].why.ends_with("It needs Core 1.3.0 or newer (the installed copy goes up to 1.2.0): update or install it, or remove this one too."), "{}", r[0].why);
    }

    #[test]
    fn what_remove_takes() {
        let list = format!("{LIST}\n[[pattern]]\nname = \"Old leftover\"\nall = [\"archive/pc/mod/Old-*.archive\"]\nremove = [\"archive/pc/mod/Old-*.archive\"]\n\
            text = \"t\"\nsource = \"s\"\ndate = \"d\"\n[[mod]]\nname = \"Broken\"\nnexus_id = 9\ndetect = [\"r6/scripts/Broken\"]\nneeds = [\"ArchiveXL\"]\n")
            .replacen("needs = [\"RED4ext\"]", "needs = [\"RED4ext\"]\nmin = { \"2.5\" = \"1.28.0\" }", 1);    // ArchiveXL 1.20 is too old, so Broken is red
        let files = [("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("r6/scripts/Broken/b.reds", None), ("r6/tweaks/broken/t.yaml", None),
                     ("archive/pc/mod/Broken.archive", None), ("archive/pc/mod/Broken.archive.xl", None), ("archive/pc/mod/BrokenAddon.archive", None), ("archive/pc/mod/!Broken.archive", None),
                     ("bin/x64/plugins/cyber_engine_tweaks/mods/Broken/init.lua", None), ("archive/pc/mod/Old-1.0.archive", None),
                     ("red4ext/plugins/ArchiveXL/ArchiveXL.dll", Some([1, 20, 0, 0])), ("r6/scripts/ArchiveXL/x.reds", None)];
        let (r, _) = run(&list, [2, 5, 0, 0], &files, "remove", &NO_ENV);
        let of = |n: &str| r.rows.iter().find(|x| x.name == n).unwrap();
        assert_eq!(of("Broken").remove, [("r6/scripts/Broken".to_string(), Part::Own), ("archive/pc/mod/!Broken.archive".into(), Part::Kin), ("archive/pc/mod/Broken.archive".into(), Part::Kin),
            ("archive/pc/mod/Broken.archive.xl".into(), Part::Kin), ("bin/x64/plugins/cyber_engine_tweaks/mods/Broken".into(), Part::Kin), ("r6/tweaks/broken".into(), Part::Kin)]);
        assert!(of("ArchiveXL").status == Status::Red && of("ArchiveXL").remove.is_empty(), "a framework is never offered");
        assert_eq!(of("Old leftover").remove, [("archive/pc/mod/Old-1.0.archive".to_string(), Part::Own)]);
        assert_eq!(unit("bin/x64/plugins/cyber_engine_tweaks/scripts/x.lua"), None);
        assert_eq!(unit("bin/x64/plugins/Fix.ASI").as_deref(), Some("bin/x64/plugins/Fix.ASI"));
        assert_eq!(unit("Archive/PC/Mod/a.archive").as_deref(), Some("Archive/PC/Mod/a.archive"));

        let game = install("remove-mo2-game", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("red4ext/plugins/ArchiveXL/ArchiveXL.dll", Some([1, 20, 0, 0]))]);
        let m = install("remove-mo2-Broken Mod", [0; 4], &[("r6/scripts/Broken/b.reds", None)]);
        fs::write(m.join("meta.ini"), "[General]\nmodid=9\nversion=2.0.1\n").unwrap();
        let r = scan(&Manifest::parse(&list).unwrap(), &game, std::slice::from_ref(&m), &NO_ENV).unwrap();
        let b = r.rows.iter().find(|x| x.name == "Broken").unwrap();
        assert!(b.remove.is_empty() && b.mo2 == [m.file_name().unwrap().to_string_lossy().into_owned()], "MO2's files are left to MO2");
        assert_eq!(b.version.as_deref(), Some("2.0.1"), "from MO2's meta.ini");
    }

    #[test]
    fn addons_that_build_on_it() {
        let r = reds("\u{feff}module A.B // c\nimport X.Y.*\nimport X.{P, Q}\n@if(ModuleExists(\"Z\"))\n\nimport Z.*\n/* import W.* */\nlet s = \"import V.*\";\n\
            public class K { func Inner() {} }\nfunc Top() {}\n@wrapMethod(K) func Wrapped() {}\nenum E { A = 0 }\n");
        assert_eq!((r.module.as_deref(), &r.imports, &r.defs), (Some("A.B"), &vec!["X.Y".to_string(), "X".into()], &vec!["K".to_string(), "Top()".into(), "E".into()]));
        assert!(r.names.contains("Inner") && !r.names.contains("V") && !r.names.contains("W"));
        assert_eq!((r.lines, r.hooks), (vec![2, 3], vec![(Hook::Shadow, "K.Wrapped".to_string(), 11)]), "its body never calls wrappedMethod()");
        let g = reds("@if(!ModuleExists(\"X\"))\nimport Y.*\n\npublic class Foo {}\nfunc Bar() {}\n@if(ModuleExists(\"A\")) @if(!ModuleExists(\"B\"))\npublic class Baz {}\n");
        assert_eq!(g.defs, ["Foo", "Bar()"], "a guarded import takes its guard; the second @if on a line counts");

        let list = format!("{LIST}\n[[mod]]\nname = \"Base\"\nnexus_id = 9\ndetect = [\"r6/scripts/Base\"]\nnotes = [{{ build = \"2.5\", text = \"t\", source = \"s\", date = \"d\" }}]\n");
        let code = [("r6/scripts/Base/core.reds", "module Base.Core\npublic class BaseThing {}\npublic func Helper() -> Int32 { return 1; }\n"),
            ("r6/scripts/Base/ui.reds", "module Base.UI\npublic class BaseView {}\n"),
            ("r6/scripts/Addon/a.reds", "module Addon.Stuff\nimport Base.UI.*\npublic class AddonThing {}\n"),        // only Base declares Base.UI
            ("r6/scripts/Second.reds", "import Addon.Stuff.AddonThing\n"),                                                  // builds on Addon
            ("r6/scripts/Patch/p.reds", "module Base.Core\n@wrapMethod(BaseThing)\npublic func Tick() { Helper(); }\n"),   // adds to Base's module
            ("red4ext/plugins/Gadget/g.reds", "import Base.UI.BaseView\n"),
            ("red4ext/plugins/ArchiveXL/x.reds", "import Base.UI.*\n"),                                                    // a framework: never offered
            ("r6/scripts/Quiet/q.reds", "module Base.Core\n// BaseThing\nclass Own { func F() -> String { return \"Helper\"; } }\n/* import Base.UI.* */\n"),
            ("r6/scripts/Optional/o.reds", "@if(ModuleExists(\"Base.UI\"))\nimport Base.UI.*\n\n@if(ModuleExists(\"Base.UI\")) import Base.UI.BaseView\n"),
            ("r6/scripts/Shared/s.reds", "import Base.Core.*\npublic class Helper { func F() -> ref<Helper> { return new Helper(); } }\n")];   // its own Helper
        let files: Vec<(&str, Option<[u16; 4]>)> = code.iter().map(|c| (c.0, None)).chain([("archive/pc/mod/Base.archive", None), ("archive/pc/mod/Addon.archive", None)]).collect();
        let game = install("addons", [2, 5, 0, 0], &files);
        let fan = install("addons-mo2-Fan Mod", [0; 4], &[("r6/scripts/Fan/f.reds", None)]);
        for (rel, c) in code { fs::write(game.join(rel), c).unwrap() }
        fs::write(fan.join("r6/scripts/Fan/f.reds"), "import Base.UI.BaseView\n").unwrap();
        let r = scan(&Manifest::parse(&list).unwrap(), &game, std::slice::from_ref(&fan), &NO_ENV).unwrap();
        let base = r.rows.iter().find(|x| x.name == "Base").unwrap();
        let on = |b: &str| Part::Uses(b.into());
        assert_eq!(base.remove, [("r6/scripts/Base".to_string(), Part::Own), ("archive/pc/mod/Base.archive".into(), Part::Kin),
            ("r6/scripts/Addon".into(), on("Base")), ("archive/pc/mod/Addon.archive".into(), on("Base")), ("r6/scripts/Patch".into(), on("Base")),
            ("r6/scripts/Second.reds".into(), on("Addon")), ("red4ext/plugins/Gadget".into(), on("Base"))]);
        assert_eq!(base.mo2, [fan.file_name().unwrap().to_string_lossy().into_owned()], "an add-on in MO2 is left to MO2");
        assert!(text(&r, "", "").contains("\tcan remove: r6/scripts/Base, archive/pc/mod/Base.archive, r6/scripts/Addon (builds on Base),"));
    }

    #[test]
    fn patterns() {
        let list = format!("{LIST}\n[[pattern]]\nname = \"Glass Fix 1.x left behind\"\nall = [\"red4ext/plugins/GlassFix\", \"archive/pc/mod/###-Glass*.archive\"]\n\
            none = [\"archive/pc/mod/keep.txt\"]\nbuild = \"2.5\"\ntext = \"Delete the old archive.\"\nsource = \"its log\"\ndate = \"2026-11-04\"\n");
        let both = [("red4ext/plugins/GlassFix/b.dll", None), ("archive/pc/mod/###-GlassFix.archive", None)];
        let hit = |files: &[(&str, Option<[u16; 4]>)], game: [u16; 4]| run(&list, game, files, "pattern", &NO_ENV).0.rows.iter().any(|x| x.name.starts_with("Glass Fix"));
        assert!(hit(&both, [2, 5, 0, 0]));
        assert!(!hit(&both[..1], [2, 5, 0, 0]));
        assert!(!hit(&[&both[..], &[("archive/pc/mod/keep.txt", None)]].concat(), [2, 5, 0, 0]));
        assert!(!hit(&both, [2, 6, 0, 0]), "a pattern for 2.5 doesn't apply to 2.6");
    }

    #[test]
    fn patterns_that_read_a_file() {
        let ex = "r6/scripts/EquipmentEx/Ex.reds";
        let list = format!("{LIST}\n[[mod]]\nname = \"W\"\nnexus_id = 7\ndetect = [\"r6/scripts/W\"]\nneeds = [\"CET\"]\n\
            [[pattern]]\nname = \"W without its script\"\nall = [\"r6/scripts/W\", \"r6/scripts/EquipmentEx/Ex_Api*.reds\", \"{ex}|!W.E.A.V.E.\"]\n\
            remove = [\"r6/scripts/W\", \"archive/pc/mod/W.archive\", \"r6/scripts/EquipmentEx/Ex_Api*.reds\", \"r6/storages/Cfg/W.card.json\", \"red4ext/plugins/ArchiveXL/keep.txt\"]\n\
            text = \"t\"\nsource = \"s\"\ndate = \"d\"\n\
            [[pattern]]\nname = \"W's script without W\"\nall = [\"{ex}|w.e.a.v.e.\"]\nnone = [\"r6/scripts/W\"]\ntext = \"t\"\nsource = \"s\"\ndate = \"d\"\n");
        let m = Manifest::parse(&list).unwrap();
        let (w, marker, newer, rest) = ("r6/scripts/W/w.reds", "r6/scripts/EquipmentEx/Ex_Api1_6_3.reds", "r6/scripts/EquipmentEx/Ex_Api1_7_0.reds", [("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("red4ext/plugins/ArchiveXL/ArchiveXL.dll", None),
            ("red4ext/plugins/ArchiveXL/keep.txt", None), ("archive/pc/mod/W.archive", None), ("r6/storages/Cfg/W.card.json", None), ("r6/storages/Cfg/other.json", None)]);
        let (orig, copy) = ("// EquipmentEx 1.3.3\nmodule EquipmentEx\n", "// ====\n// W.E.A.V.E. - Wardrobe\n// Module: EquipmentEx Core (Modified)\nmodule EquipmentEx\n");
        let go = |name: &str, files: &[&str], script: &str| {
            let root = install(name, [2, 5, 0, 0], &rest.iter().copied().chain(files.iter().map(|f| (*f, None))).chain([(ex, None)]).collect::<Vec<_>>());
            fs::write(root.join(ex), script).unwrap();
            scan(&m, &root, &[], &NO_ENV).unwrap()
        };
        let row = |r: &Report, n: &str| r.rows.iter().position(|x| x.name == n);
        let strays = [(marker.to_string(), Part::Stray), (newer.into(), Part::Stray), ("r6/storages/Cfg/W.card.json".into(), Part::Stray)];

        let r = go("reads-original", &[w, marker, newer], orig);                                  // W's folder with the other mod's own script
        let p = &r.rows[row(&r, "W without its script").unwrap()];
        assert_eq!(p.remove, [&[("archive/pc/mod/W.archive".to_string(), Part::Own), ("r6/scripts/W".into(), Part::Own)][..], &strays[..]].concat(),
                   "its entries, then its single files elsewhere, each one a `*` matches; never a framework's file or the folder a stray sits in");
        assert_eq!(r.rows[row(&r, "W").unwrap()].remove[2..], strays, "whichever row removes W's entries offers its strays");
        assert!(r.rows[row(&r, "Equipment-EX").unwrap()].remove.iter().all(|x| x.1 != Part::Stray) && row(&r, "W's script without W").is_none());
        assert!(text(&r, "", "").contains("r6/storages/Cfg/W.card.json (single file)"));

        let r = go("reads-copy", &[w, marker], copy);                                       // as W installs it: nothing to say
        assert!(row(&r, "W without its script").is_none() && row(&r, "W's script without W").is_none());
        let r = go("reads-no-marker", &[w], orig);                                          // a W that never shipped a copy
        assert!(row(&r, "W without its script").is_none());
        let r = go("reads-left", &[marker], copy);                                          // W's copy left behind
        assert!(row(&r, "W without its script").is_none() && r.rows[row(&r, "W's script without W").unwrap()].remove.is_empty());
        assert!(says(&[&[b' '; 4000][..], b"W.E.A.V.E."].concat(), "w.e.a.v.e.") && !says(&[&[b' '; 4090][..], b"W.E.A.V.E."].concat(), "W.E.A.V.E."), "only the first 4 KB");

        // apps before 2.1.0 accept such a list and find no file by that name, so they never match it
        let old = format!("{ex}|!W.E.A.V.E.");
        assert!(inside(&old) && resolve(&r.game, &old).is_none() && resolve(&r.game, ex).is_some());
        let bad = |from: &str, to: &str| Manifest::parse(&list.replace(from, to)).unwrap_err();
        assert!(bad("none = [\"r6/scripts/W\"]", "none = [\"r6/scripts/W/w.reds|x\"]").contains("belongs in `all`"));
        assert!(bad("\"r6/storages/Cfg/W.card.json\"", "\"r6/storages/Cfg/W.card.json|x\"").contains("belongs in `all`"));
        assert!(bad("|!W.E.A.V.E.", "|!").contains("some text") && bad("|w.e.a.v.e.", "|").contains("some text"));
        for outside in ["bin/x64/version.dll", "r6/storages/W.json", "r6/config/x.json", "archive/pc/content/a.archive"] {
            assert!(bad("r6/storages/Cfg/W.card.json", outside).contains("isn't a mod entry"), "{outside}");
        }
        assert!(stray("R6/Storages/Cfg/a/b.json") && stray("r6/scripts/X/sub/a.reds") && !stray("r6/scripts/X") && !stray("bin/x64/plugins/a.asi") && whole("r6/scripts/X"));
    }

    /// A minimal .archive: its header and file index, with each file's path and the day (since 1970) it was packed.
    fn rdar(files: &[(&str, i64)]) -> Vec<u8> {
        let mut b = [&b"RDAR\x0c\0\0\0"[..], &40u64.to_le_bytes(), &[0; 40], &(files.len() as u32).to_le_bytes(), &[0; 8]].concat();
        for (p, day) in files { b.extend([&hash(p).to_le_bytes()[..], &((day + 134_774) * 864_000_000_000).to_le_bytes(), &[0; 40]].concat()) }
        b
    }

    #[test]
    fn stale_sound_index() {
        let (opus, events) = ("base/sound/soundbanks/sfx_container.opusinfo", "base\\sound\\event\\eventsmetadata.json");
        assert_eq!((hash(opus), hash(events)), (0xb73a_6e17_4edb_0225, 0xd7b9_08a4_d0e7_9997), "the hashes in the game's own index");
        let (patch, before, after) = (20_741, 20_487, 20_752);     // 2026-10-15 (2.5), 2026-02-03, 2026-10-26
        let archives: [(&str, Vec<u8>); 8] = [
            ("archive/pc/content/audio_1_general.archive", rdar(&[(events, patch), ("base/a.ent", patch)])),
            ("archive/pc/content/audio_2_soundbanks.archive", rdar(&[(opus, patch - 400)])),
            ("archive/pc/ep1/audio_2_soundbanks.archive", rdar(&[(opus, patch)])),                  // the newest copy is the game's
            ("archive/pc/mod/###MuteMenuHum.archive", rdar(&[("base/a.ent", 1), (events, 20_156)])),
            ("archive/pc/mod/##meme_tv.archive", rdar(&[(opus, before), (events, before)])),       // both files: one row
            ("archive/pc/mod/NewSounds.archive", rdar(&[(events, after)])),                         // made for this patch
            ("archive/pc/mod/NoDate.archive", rdar(&[(opus, -134_774)])),                           // packed at 0: unknown
            ("archive/pc/mod/Broken.archive", b"RDAR".to_vec()),
        ];
        let files: Vec<(&str, Option<[u16; 4]>)> = archives.iter().map(|a| (a.0, None)).chain([("archive/pc/mod/##meme_tv.archive.xl", None)]).collect();
        let game = install("sound", [2, 5, 0, 0], &files);
        let mo2 = install("sound-mo2-Old TV", [0; 4], &[("archive/pc/mod/OldTV.archive", None)]);
        for (rel, b) in &archives { fs::write(game.join(rel), b).unwrap() }
        fs::write(mo2.join("archive/pc/mod/OldTV.archive"), rdar(&[(opus, before)])).unwrap();
        let r = scan(&Manifest::parse(BUILT_IN).unwrap(), &game, std::slice::from_ref(&mo2), &NO_ENV).unwrap();
        let red: Vec<(&str, &str)> = r.rows.iter().filter(|x| x.status == Status::Red).map(|x| (x.name.as_str(), x.why.as_str())).collect();
        assert_eq!(red.iter().map(|x| x.0).collect::<Vec<_>>(), ["###MuteMenuHum", "##meme_tv", "ArchiveXL", "OldTV"], "ArchiveXL: its .xl needs it");
        assert_eq!(red[1].1, "Built for an older patch: replaces the game's sound index; causes missing sounds. Its copy is from 2026-02-03, \
            the game's from 2026-10-15 (maintainer's 2.5 install, 2026-11-08).");
        let tv = &r.rows[1];
        assert_eq!(tv.remove, [("archive/pc/mod/##meme_tv.archive".to_string(), Part::Own), ("archive/pc/mod/##meme_tv.archive.xl".into(), Part::Kin)]);
        assert!(r.rows[3].remove.is_empty() && r.rows[3].mo2 == [name(&mo2)], "MO2's files are left to MO2");
        assert!(resolve(&game, "archive/pc/mod/*.archive/base/sound/event/eventsmetadata.json").is_none(), "older versions never match such a path");
    }

    /// A Public folder with what the game's Mods menu downloaded: `files` (path, content).
    fn public(name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("ccc-test-{name}-public-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (rel, b) in files { fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap(); fs::write(root.join(rel), b).unwrap() }
        root
    }

    #[test]
    fn mods_menu_mods() {
        let lamp = rdar(&[("base/lamp.mesh", 1), ("base/pole.mesh", 1)]);
        let game = install("menu", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("archive/pc/mod/Lights.archive", None), ("r6/scripts/Sorter/s.reds", None),
                                                  ("r6/c77/Test/Shine/shine.archive", None)]);
        fs::write(game.join("archive/pc/mod/Lights.archive"), &lamp).unwrap();
        fs::write(game.join("r6/c77/Test/Shine/shine.archive"), rdar(&[("base/other.mesh", 1)])).unwrap();           // a creator's test copy
        let public = public("menu", &[("mod.io/7/mods/101/Glow/glow.archive", &lamp), ("mod.io/7/mods/101/Glow/glow.archive.xl", b"{}"),   // JSON here: no ArchiveXL
            ("mod.io/7/mods/202/bright.archive", &rdar(&[("base/lamp.mesh", 1)])), ("mod.io/7/mods/202/scripts/bright.redscripts", b"x"),
            ("mod.io/7/mods/202/scripts/bright.redscripts.h64", b"x"), ("mod.io/8/mods/303/Mats/tweaks/mats.json", b"{}"),
            ("mod.io/7/mods/404/readme.txt", b""), ("mod.io/7/metadata/state.json", b"{}")]);                              // nothing a mod loads, and never read
        let env = Env { menu: Some(public.clone()), ..NO_ENV };
        let run = |env: &Env| scan(&Manifest::parse(LIST).unwrap(), &game, &[], env).unwrap();
        let r = run(&env);
        let t = text(&r, "", "");
        assert!(r.net.menu == 4 && t.contains("\nMods menu: 4 mods downloaded. Report only: the app never changes them and doesn't read which are enabled.\n"), "{t}");
        let lines: Vec<(&str, &str)> = r.net.overlaps.iter().flat_map(|x| x.lines.iter().map(|l| (x.title.as_str(), l.as_str()))).collect();
        let unknown = "only one copy takes effect, and which one isn't known for Mods menu mods.";
        assert_eq!(lines, [("Lights and bright (Mods menu 202)", format!("Lights.archive and bright.archive hold 1 of the same game files: {unknown}").as_str()),
                           ("Lights and Glow (Mods menu 101)", &format!("Lights.archive and glow.archive hold 2 of the same game files: {unknown}")),
                           ("bright (Mods menu 202) and Glow (Mods menu 101)", &format!("bright.archive and glow.archive hold 1 of the same game files: {unknown} \
                             The game allows only one replacer of a file to be active."))], "contained mods, compared only with Mods menu mods; Shine overlaps nothing");
        assert_eq!(r.net.notice.as_deref(), Some("bright (Mods menu 202) and mats (Mods menu 303) ship compiled scripts or tweaks, which the app can't read, \
                                                  so it can't check them against your script and tweak mods."));
        assert!(t.contains("Framework Net: 0 cores, 3 overlaps, 0 engine-reaching\n\tnotice: bright (Mods menu 202) and mats") && t.contains("\toverlap: Lights and Glow (Mods menu 101)\n"), "{t}");
        assert!(r.rows.iter().all(|x| x.status == Status::Green), "no verdict, and no ArchiveXL for an .archive.xl that's JSON: {t}");
        // a dropped mod gets the same notes
        let c = crate::candidate::Candidate { name: "Lamp".into(), files: vec![("archive/pc/mod/lamp.archive".into(), crate::candidate::Got::Index(vec![hash("base/lamp.mesh")], 1))], ..Default::default() };
        let notes = crate::candidate::precheck(&r.installed, &crate::net::List::EMPTY, &c).notes;
        assert!(notes.contains(&format!("With Glow (Mods menu 101): lamp.archive and glow.archive hold 1 of the same game files: {unknown}")), "{notes:?}");

        // the notice needs a script or tweak mod to check them against, and a Mods menu mod that ships compiled scripts or tweaks
        fs::remove_dir_all(game.join("r6/scripts")).unwrap();
        assert!(run(&env).net.notice.is_none());
        fs::create_dir_all(game.join("r6/tweaks")).unwrap();
        fs::write(game.join("r6/tweaks/t.yaml"), "Items.X.price: 1\n").unwrap();
        assert!(run(&env).net.notice.is_some_and(|n| n.starts_with("bright (Mods menu 202) and mats")));
        for d in ["mod.io/7/mods/202/scripts", "mod.io/8"] { fs::remove_dir_all(public.join(d)).unwrap() }
        let r = run(&env);
        assert!(r.net.notice.is_none() && r.net.menu == 3);
        // links and junctions aren't followed, whether to a mod folder or to the whole tree
        #[cfg(unix)] {
            std::os::unix::fs::symlink(public.join("mod.io/7/mods/101"), public.join("mod.io/7/mods/505")).unwrap();
            fs::create_dir_all(public.join("Linked")).unwrap();
            std::os::unix::fs::symlink(public.join("mod.io"), public.join("Linked/mod.io")).unwrap();
            assert_eq!((run(&env).net.menu, run(&Env { menu: Some(public.join("Linked")), ..NO_ENV }).net.menu), (3, 1), "only Shine, in r6/c77");
        }
        for d in [&game, &public] { fs::remove_dir_all(d).unwrap() }
    }

    #[test]
    fn mods_menu_mods_are_never_offered() {
        let opus = "base/sound/soundbanks/sfx_container.opusinfo";
        let game = install("menu-sound", [2, 5, 0, 0], &[("archive/pc/ep1/audio_2_soundbanks.archive", None), ("archive/pc/mod/hum.archive", None), ("r6/c77/Hum/Hum/hum.archive", None)]);
        fs::write(game.join("archive/pc/ep1/audio_2_soundbanks.archive"), rdar(&[(opus, 20_741)])).unwrap();      // the game's own, from 2026-10-15
        fs::write(game.join("archive/pc/mod/hum.archive"), rdar(&[("base/a.ent", 1)])).unwrap();                  // the same name, and nothing stale
        fs::write(game.join("r6/c77/Hum/Hum/hum.archive"), rdar(&[(opus, 20_487)])).unwrap();                     // from 2026-02-03
        let public = public("menu-sound", &[("mod.io/7/mods/55/Hum/hum.archive", &rdar(&[(opus, 20_487)]))]);
        let r = scan(&Manifest::parse(BUILT_IN).unwrap(), &game, &[], &Env { menu: Some(public.clone()), ..NO_ENV }).unwrap();
        let red: Vec<(&str, &str)> = r.rows.iter().filter(|x| x.status == Status::Red).map(|x| (x.name.as_str(), x.why.as_str())).collect();
        let why = "Built for an older patch: replaces the game's sound index; causes missing sounds. Its copy is from 2026-02-03, the game's from 2026-10-15 \
            (maintainer's 2.5 install, 2026-11-08). It's hum.archive in a Mods menu mod: disable that mod in the game's Mods menu if it's enabled. \
            The app can't tell whether it is, so this stays red while the mod is downloaded.";
        assert_eq!(red, [("Hum (Mods menu 55)", why), ("Hum (r6/c77/Hum)", why)], "red, as the same archive in archive/pc/mod would be");
        assert!(r.rows.iter().all(|x| x.remove.is_empty() && x.mo2.is_empty() && x.vortex.is_empty()), "nothing offered, not even archive/pc/mod/hum.archive");
        assert!(!text(&r, "", "").contains("can remove"));
        for d in [&game, &public] { fs::remove_dir_all(d).unwrap() }
    }

    #[test]
    fn nothing_changes_without_mods_menu_mods() {
        let game = install("no-menu", [2, 5, 0, 0], &[("red4ext/RED4ext.dll", Some([1, 31, 0, 0])), ("archive/pc/mod/Lights.archive", None), ("archive/pc/mod/Lamps.archive", None),
                                                     ("r6/scripts/SortA/a.reds", None), ("r6/scripts/SortB/b.reds", None)]);
        for f in ["Lights", "Lamps"] { fs::write(game.join(format!("archive/pc/mod/{f}.archive")), rdar(&[("base/lamp.mesh", 1)])).unwrap() }
        for f in ["SortA/a.reds", "SortB/b.reds"] { fs::write(game.join("r6/scripts").join(f), "@replaceMethod(Builder)\npublic func Sort() {}\n").unwrap() }
        let public = public("no-menu", &[("mod.io/7/mods/101/readme.txt", b""), ("mod.io/7/metadata/x.archive", b""), ("Documents/y.archive", b"")]);   // no mod in it
        let run = |env: &Env| text(&scan(&Manifest::parse(LIST).unwrap(), &game, &[], env).unwrap(), "", "");
        let (without, with) = (run(&NO_ENV), run(&Env { menu: Some(public.clone()), ..NO_ENV }));
        assert!(without == with && !with.contains("Mods menu") && with.contains("\toverlap: SortA and SortB\n") && !with.contains("Lamps.archive"), "{with}");
        for d in [&game, &public] { fs::remove_dir_all(d).unwrap() }
    }

    #[test]
    fn log_parsing() {
        assert_eq!(log_name("red4ext-2026-11-04-03-19-14.log"), Some(("red4ext", "20261104031914".into())));
        assert_eq!(log_name("ArchiveXL-2026-11-04-03-10-45.1.log"), None);
        assert_eq!(log_name("input_loader.log"), None);
        assert_eq!(log_name("é-2026-11-04-03-19-14.log").map(|x| x.0), Some("é"));
        assert_eq!(error_line("[2026-11-04 03:06:10.124] [error   ] [ 60624] [REDGraph] [crash] thread 1"), Some((Some("REDGraph"), "[crash] thread 1")));
        assert_eq!(error_line("[2026-11-04 02:57:37.735] [error   ] [ 75516] [NCA Wardrobe Guard] guard disabled"), Some((Some("NCA Wardrobe Guard"), "guard disabled")));
        assert_eq!(error_line("[2026-11-04 03:10:45.789] [37264] [info] ArchiveXL 1.28.6 is starting..."), None);
        assert_eq!(error_line("no brackets [error] here"), None);
    }

    #[test]
    fn updated_since_the_backup() {
        assert_eq!(base("archive/pc/mod/IAC 2.31 - Basilisk.xl").as_deref(), Some("archive/pc/mod|.xl|iac basilisk"));
        assert_eq!(base("archive/pc/mod/Judy_Cleaned_v2.0.xl"), base("archive/pc/mod/judy_cleaned.xl"));
        assert_ne!(base("archive/pc/mod/A.xl"), base("archive/pc/mod/A.archive"));
        assert_eq!(base("r6/scripts/v1.2"), None);
        let g = install("updated", [2, 5, 0, 0], &[("archive/pc/mod/Same.xl", None), ("archive/pc/mod/IAC 2.31 - Road.xl", None), ("r6/tweaks/Old/t.yaml", None),
            ("archive/pc/mod/Again.xl", None), ("archive/pc/mod/Gone.xl", None)]);
        let old = SystemTime::now() - Duration::from_secs(86_400);
        for f in ["archive/pc/mod/Same.xl", "archive/pc/mod/IAC 2.31 - Road.xl", "r6/tweaks/Old/t.yaml", "archive/pc/mod/Again.xl"] {
            fs::File::options().write(true).open(g.join(f)).unwrap().set_modified(old).unwrap();
        }
        for (n, p) in [("Same", "archive/pc/mod/Same.xl"), ("IAC", "archive/pc/mod/IAC 2.31 - Road.xl"), ("Old", "r6/tweaks/Old"), ("Again", "archive/pc/mod/Again.xl"), ("Gone", "archive/pc/mod/Gone.xl")] {
            crate::remove::backup(&g, n, "", &[p.to_string()]).unwrap();
        }
        fs::write(g.join("archive/pc/mod/Same.xl"), "new").unwrap();                     // updated under the same name
        fs::write(g.join("archive/pc/mod/IAC 2.5 - Road.xl"), "2.5").unwrap();           // another version in the name
        fs::write(g.join("archive/pc/mod/Gone 2.xl"), "").unwrap();                      // older than the backed-up copy: not an update
        fs::File::options().write(true).open(g.join("archive/pc/mod/Gone 2.xl")).unwrap().set_modified(old - Duration::from_secs(86_400)).unwrap();
        fs::create_dir_all(g.join("r6/tweaks/Old")).unwrap();
        fs::write(g.join("r6/tweaks/Old/t.yaml"), "new").unwrap();
        fs::write(g.join("archive/pc/mod/Again.xl"), "").unwrap();                       // the same file installed again, dated today
        fs::write(g.join("archive/pc/mod/Again.archive"), "").unwrap();                  // same name, another kind of entry
        let r = scan(&Manifest::parse(LIST).unwrap(), &g, &[], &NO_ENV).unwrap();
        let mut got: Vec<(&str, Vec<(String, String)>)> = r.updated.iter().map(|u| (u.backup.name.as_str(), u.newer.clone())).collect();
        got.sort();
        let pair = |a: &str, b: &str| vec![(a.to_string(), b.to_string())];
        assert_eq!(got, vec![("IAC", pair("archive/pc/mod/IAC 2.31 - Road.xl", "archive/pc/mod/IAC 2.5 - Road.xl")),
                             ("Old", pair("r6/tweaks/Old", "r6/tweaks/Old")), ("Same", pair("archive/pc/mod/Same.xl", "archive/pc/mod/Same.xl"))]);
        assert!(text(&r, "", "").contains("Updated since its backup: IAC") && !r.vortex);
    }

    #[test]
    fn a_script_in_two_roots_is_read_once() {
        let d = std::env::temp_dir().join(format!("ccc-two-roots-{}", std::process::id()));
        for r in ["a", "b"] { fs::create_dir_all(d.join(r).join("r6/scripts/X")).unwrap(); fs::write(d.join(r).join("r6/scripts/X/a.reds"), "module M\npublic class K {}\n").unwrap(); }
        let v = scripts(&[&d.join("a"), &d.join("b")]);
        assert_eq!((v.len(), v[0].root), (1, 0));        // the first root (highest MO2 priority) wins
        fs::remove_dir_all(&d).unwrap();
    }
}
