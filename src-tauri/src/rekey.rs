//! The one-time rename of existing tickets and roadmap features to project
//! keys (`STORY-3` -> `TIDE-3`): the pure old-to-new map, the whole-word text
//! rewrite, the journal file `<first component>/.mezkaa/rekey.json` that lets an
//! interrupted rename carry on, and `apply`, which rewrites every store that
//! holds a ticket or feature id through the journal: the tickets' files and
//! frontmatter, the roadmap's files, the answers, notices, timelines, dismissed
//! list, PR records and the files named after a ticket in each component's
//! `.mezkaa/`, the per-ticket baseline cache (cleared), and, behind `RekeyDb`,
//! the SQLite fields and the crash marker. Every step is safe to repeat. When
//! it runs (and the guard while a journal is pending) is the launch's business.
//! `launch` runs it for one project at launch (`rekey_at_launch` in `lib.rs`): the wait rule
//! (`work_in_flight`), the journal, `apply`, the counter and the two notices; `pending` is the
//! central guard every ticket command asks first while a journal stands.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::keys;

/// The journal's file name, inside `<root>/.mezkaa/`.
pub const JOURNAL: &str = "rekey.json";

/// What an interrupted rename needs to resume: the key, the maps of every component and of the features, the
/// highest number used and the last error, if any.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Journal {
    pub key: String,
    /// The project's name, for the guard's text (`pending`).
    #[serde(default)]
    pub project: String,
    /// Component root -> old id -> new id.
    pub tickets: BTreeMap<String, BTreeMap<String, String>>,
    /// Old feature id -> new id.
    pub features: BTreeMap<String, String>,
    pub last_n: u32,
    pub error: Option<String>,
}

/// `<prefix>-<n>` with an optional `-P<k>` tail kept as written.
fn parse(id: &str) -> Option<(&str, u32, &str)> {
    let (prefix, tail) = id.split_once('-')?;
    let end = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
    if end == 0 {
        return None;
    }
    let n = tail[..end].parse().ok()?;
    let rest = &tail[end..];
    if !rest.is_empty() {
        let k = rest.strip_prefix("-P")?;
        if k.is_empty() || !k.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    Some((prefix, n, rest))
}

/// The map from old ids to `<KEY>-<n>` ids, and the highest number used.
/// Ids already keyed map to themselves and are left out.
pub fn build_map(
    key: &str,
    tickets: &[(String, String)],
    features: &[String],
) -> (BTreeMap<String, BTreeMap<String, String>>, BTreeMap<String, String>, u32) {
    let mut tmaps: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut fmap: BTreeMap<String, String> = BTreeMap::new();
    let mut taken: BTreeSet<u32> = BTreeSet::new();

    // Component order as first seen, then ids in numeric order.
    let mut comps: Vec<&str> = Vec::new();
    for (c, _) in tickets {
        if !comps.contains(&c.as_str()) {
            comps.push(c);
        }
    }
    let mut sorted: Vec<(usize, &str, &str)> = tickets
        .iter()
        .map(|(c, id)| (comps.iter().position(|x| *x == c).unwrap_or(0), c.as_str(), id.as_str()))
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| keys::cmp_ids(a.2, b.2)));
    // The same id twice in one component is one ticket.
    let mut seen = BTreeSet::new();
    sorted.retain(|t| seen.insert((t.0, t.2)));

    // What is already keyed occupies its number.
    for id in sorted.iter().map(|t| t.2).chain(features.iter().map(|s| s.as_str())) {
        if let Some((p, n, _)) = parse(id) {
            if p.eq_ignore_ascii_case(key) {
                taken.insert(n);
            }
        }
    }

    // Pass 1: legacy tickets claim their own number, the first claimant wins.
    // A base is (component, number); its split phases follow it.
    let mut base_new: BTreeMap<(usize, String), u32> = BTreeMap::new();
    let mut later: Vec<usize> = Vec::new(); // indexes into `sorted` needing the next free
    for (i, (ci, _, id)) in sorted.iter().enumerate() {
        match parse(id) {
            Some((p, _, _)) if p.eq_ignore_ascii_case(key) => {}
            Some((p, n, rest)) if p.eq_ignore_ascii_case("STORY") => {
                let base = (*ci, id[..id.len() - rest.len()].to_string());
                if base_new.contains_key(&base) {
                    continue;
                }
                if taken.contains(&n) {
                    later.push(i);
                } else {
                    taken.insert(n);
                    base_new.insert(base, n);
                }
            }
            _ => later.push(i),
        }
    }

    let mut next = taken.iter().next_back().copied().unwrap_or(0);
    let mut free = |taken: &mut BTreeSet<u32>| {
        next += 1;
        taken.insert(next);
        next
    };

    // Pass 2: clashes and hand-typed ids get the next free number.
    for i in later {
        let (ci, comp, id) = sorted[i];
        match parse(id) {
            Some((p, _, rest)) if p.eq_ignore_ascii_case("STORY") => {
                let base = (ci, id[..id.len() - rest.len()].to_string());
                if !base_new.contains_key(&base) {
                    let m = free(&mut taken);
                    base_new.insert(base, m);
                }
            }
            _ => {
                let m = free(&mut taken);
                tmaps.entry(comp.to_string()).or_default().insert(id.to_string(), keys::format_id(key, m));
            }
        }
    }
    for (ci, comp, id) in &sorted {
        if let Some((p, _, rest)) = parse(id) {
            if p.eq_ignore_ascii_case("STORY") {
                if let Some(m) = base_new.get(&(*ci, id[..id.len() - rest.len()].to_string())) {
                    tmaps
                        .entry(comp.to_string())
                        .or_default()
                        .insert(id.to_string(), format!("{}{rest}", keys::format_id(key, *m)));
                }
            }
        }
    }

    // Features after the tickets, in order of their number.
    let mut feats: Vec<&str> = features.iter().map(|s| s.as_str()).collect();
    feats.sort_by(|a, b| keys::cmp_ids(a, b));
    for id in feats {
        if let Some((p, _, _)) = parse(id) {
            if p.eq_ignore_ascii_case(key) {
                continue;
            }
        }
        let m = free(&mut taken);
        fmap.insert(id.to_string(), keys::format_id(key, m));
    }

    let last = taken.iter().next_back().copied().unwrap_or(0);
    (tmaps, fmap, last)
}

fn journal_path(root: &Path) -> PathBuf {
    root.join(".mezkaa").join(JOURNAL)
}

/// The journal, or `None` when there is none.
pub fn read_journal(root: &Path) -> Result<Option<Journal>, String> {
    let p = journal_path(root);
    match std::fs::read_to_string(&p) {
        Ok(s) => serde_json::from_str(&s).map(Some).map_err(|e| format!("rekey journal is unreadable: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("rekey journal could not be read: {e}")),
    }
}

/// Writes the journal whole: a temporary file, then a rename.
pub fn write_journal(root: &Path, j: &Journal) -> Result<(), String> {
    let p = journal_path(root);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("rekey journal folder: {e}"))?;
    }
    let tmp = p.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(j).map_err(|e| e.to_string())?;
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("rekey journal write: {e}"))?;
        f.write_all(text.as_bytes()).map_err(|e| format!("rekey journal write: {e}"))?;
        f.sync_all().map_err(|e| format!("rekey journal sync: {e}"))?;
    }
    std::fs::rename(&tmp, &p).map_err(|e| format!("rekey journal rename: {e}"))
}

/// Removes the journal; no journal is fine.
pub fn clear_journal(root: &Path) -> Result<(), String> {
    match std::fs::remove_file(journal_path(root)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("rekey journal could not be removed: {e}")),
    }
}

/// The new id for `old` as met in `component`: the component's own map first;
/// else another component's map, only when exactly one holds that id; the
/// features' map for a feature id; else `None`. Ids match ignoring case.
pub fn resolve(j: &Journal, component: &str, old: &str) -> Option<String> {
    resolve_where(j, component, &|k| k.eq_ignore_ascii_case(old))
}

/// `resolve` with the old id matched by `hit` (a file stem, say).
fn resolve_where(j: &Journal, component: &str, hit: &dyn Fn(&str) -> bool) -> Option<String> {
    let find = |m: &BTreeMap<String, String>| m.iter().find(|(k, _)| hit(k)).map(|(_, v)| v.clone());
    if let Some(own) = j.tickets.get(component) {
        if let Some(v) = find(own) {
            return Some(v);
        }
    }
    let others: Vec<String> = j
        .tickets
        .iter()
        .filter(|(c, _)| c.as_str() != component)
        .filter_map(|(_, m)| find(m))
        .collect();
    if others.len() == 1 {
        return others.into_iter().next();
    }
    if others.is_empty() {
        return find(&j.features);
    }
    None
}

/// Replaces each id the journal knows where it stands as a whole word: not
/// touching a character of `[A-Za-z0-9_-]` on either side, case ignored. The
/// replacement is the new id as stored. Only a word shaped like an id
/// (`<prefix>-<n>`, a `-P<k>` phase after it) counts: a hand-typed id such as
/// `1` or `setup` is an ordinary word in prose and is left there.
pub fn rewrite_ids(text: &str, j: &Journal, component: &str) -> String {
    rewrite_words(text, &|w| id_shaped(w, j, component))
}

/// `resolve`, for a word or a stored engine text that is shaped like an id.
fn id_shaped(w: &str, j: &Journal, component: &str) -> Option<String> {
    parse(w).and_then(|_| resolve(j, component, w))
}

/// Replaces each whole word (a run of `[A-Za-z0-9_-]`) for which `new_of`
/// gives a new id; every other character is kept as it is.
fn rewrite_words(text: &str, new_of: &dyn Fn(&str) -> Option<String>) -> String {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if !run.is_empty() {
            match new_of(run) {
                Some(n) => out.push_str(&n),
                None => out.push_str(run),
            }
            run.clear();
        }
    };
    for c in text.chars() {
        if is_word(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

// ---- applying the journal (spec §4.3, §4.4) --------------------------------

/// Mezkaa's own stores outside the project's folders: the SQLite fields and the
/// crash marker. One production construction (`AppRekeyDb` in `lib.rs`).
pub trait RekeyDb {
    fn rekey(&self, roots: &[PathBuf], j: &Journal) -> Result<(), String>;
}

/// Rewrites every stored reference of the project through the journal (spec
/// §4.3): `roots` are its components, the first first, named in the journal by
/// `to_string_lossy`. Each step is safe to repeat (§4.4): a file is renamed only
/// when the new name is free, and a field is rewritten only when the map knows
/// its value, so a field already new stays. Run again from the same journal
/// after a cut anywhere, it ends in the same state. The first failing step's
/// error is returned and nothing after it runs.
pub fn apply(roots: &[PathBuf], j: &Journal, db: &dyn RekeyDb) -> Result<(), String> {
    apply_until(roots, j, db, usize::MAX)?;
    for r in roots {
        remove_tmp_files(r);
    }
    Ok(())
}

/// Removes stray `*.rekey.tmp` files (a cut between write and rename) from the folders
/// `apply` writes in; best effort.
fn remove_tmp_files(root: &Path) {
    let mut dirs = vec![root.join(".mezkaa"), crate::config::stories_path(root), crate::roadmap_store::project_dir(root)];
    if let Ok(rd) = std::fs::read_dir(root.join(".mezkaa")) {
        dirs.extend(rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
    }
    dirs.sort();
    dirs.dedup();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_file() && p.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".rekey.tmp")) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// Runs the first `stop` steps, in order; returns how many ran.
fn apply_until(roots: &[PathBuf], j: &Journal, db: &dyn RekeyDb, stop: usize) -> Result<usize, String> {
    type Step<'a> = Box<dyn Fn() -> Result<(), String> + 'a>;
    let mut steps: Vec<Step> = Vec::new();
    // The tickets first: the later steps' file paths follow their new names.
    for r in roots {
        steps.push(Box::new(move || tickets(r, j)));
    }
    for r in roots {
        steps.push(Box::new(move || answers(r, j)));
        steps.push(Box::new(move || per_ticket(r, j)));
        steps.push(Box::new(move || notifications(r, j)));
        steps.push(Box::new(move || timelines(r, j)));
        steps.push(Box::new(move || dismissed(r, j)));
        steps.push(Box::new(move || pr_records(r, j)));
    }
    if let Some(first) = roots.first() {
        // Its errors name the file only (`roadmap.json could not be read`): the folder is added.
        steps.push(Box::new(move || {
            roadmap(first, roots, j)
                .map_err(|e| format!("{e} (in {})", crate::roadmap_store::project_dir(first).display()))
        }));
    }
    for r in roots {
        steps.push(Box::new(move || baseline(r)));
    }
    steps.push(Box::new(move || db.rekey(roots, j)));
    let mut ran = 0;
    for s in steps.iter().take(stop) {
        s()?;
        ran += 1;
    }
    Ok(ran)
}

fn comp_key(root: &Path) -> String {
    root.to_string_lossy().into_owned()
}

fn find_ci(m: &BTreeMap<String, String>, old: &str) -> Option<String> {
    m.iter().find(|(k, _)| k.eq_ignore_ascii_case(old)).map(|(_, v)| v.clone())
}

/// The new id of a ticket of `component` itself.
fn own(j: &Journal, component: &str, old: &str) -> Option<String> {
    j.tickets.get(component).and_then(|m| find_ci(m, old))
}

/// The new id of a roadmap feature.
fn feature(j: &Journal, old: &str) -> Option<String> {
    find_ci(&j.features, old)
}

/// Sets `s` to `new_of(s)` when the map knows it; true when it changed.
fn set(s: &mut String, new_of: &dyn Fn(&str) -> Option<String>) -> bool {
    match new_of(s) {
        Some(n) if n != *s => {
            *s = n;
            true
        }
        _ => false,
    }
}

fn set_all(v: &mut [String], new_of: &dyn Fn(&str) -> Option<String>) -> bool {
    v.iter_mut().fold(false, |ch, s| set(s, new_of) | ch)
}

/// The JSON string at `v`, rewritten; true when it changed.
fn set_json(v: Option<&mut serde_json::Value>, new_of: &dyn Fn(&str) -> Option<String>) -> bool {
    match v {
        Some(serde_json::Value::String(s)) => set(s, new_of),
        _ => false,
    }
}

/// Every string in the JSON array at `v`.
fn set_json_all(v: Option<&mut serde_json::Value>, new_of: &dyn Fn(&str) -> Option<String>) -> bool {
    match v {
        Some(serde_json::Value::Array(a)) => a.iter_mut().fold(false, |ch, x| set_json(Some(x), new_of) | ch),
        _ => false,
    }
}

/// Every string value anywhere in `v` that is exactly an old id (an engine's
/// stored answer, whose shape is not typed here). Only an id-shaped string
/// counts, so a draft key `a` is never taken for a hand-typed ticket `a`.
fn set_json_deep(v: &mut serde_json::Value, new_of: &dyn Fn(&str) -> Option<String>) -> bool {
    match v {
        serde_json::Value::String(s) => parse(s).is_some() && set(s, new_of),
        serde_json::Value::Array(a) => a.iter_mut().fold(false, |ch, x| set_json_deep(x, new_of) | ch),
        serde_json::Value::Object(o) => o.values_mut().fold(false, |ch, x| set_json_deep(x, new_of) | ch),
        _ => false,
    }
}

/// Writes `bytes` beside `path` and renames it over, so a cut leaves the old
/// file or the new one, never half of either.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!("{name}.rekey.tmp"));
    let fail = |e: std::io::Error| format!("{} could not be written: {e}", path.display());
    {
        let mut f = std::fs::File::create(&tmp).map_err(fail)?;
        f.write_all(bytes).map_err(fail)?;
        f.sync_all().map_err(fail)?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        fail(e)
    })
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{} could not be read: {e}", path.display()))
}

/// The entries of `dir`, sorted; a folder that is not there has none.
fn entries(dir: &Path) -> Result<Vec<PathBuf>, String> {
    match std::fs::read_dir(dir) {
        Ok(rd) => {
            let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            v.sort();
            Ok(v)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{} could not be listed: {e}", dir.display())),
    }
}

/// Renames `from` to `to` only when `to` is free; true when renamed.
fn rename_if_free(from: &Path, to: &Path) -> Result<bool, String> {
    if from == to || to.exists() {
        return Ok(false);
    }
    std::fs::rename(from, to)
        .map(|_| true)
        .map_err(|e| format!("{} could not be renamed to {}: {e}", from.display(), to.display()))
}

/// A ticket file's text with its ids rewritten (spec §4.3): the frontmatter's
/// top-level `id` (through the component's own map), `depends_on` and
/// `split_from` (through `resolve`), `roadmap_feature` (the features' map), and
/// the body's whole words (`rewrite_ids`). Every other byte is kept: the BOM,
/// line endings, quoting, the other keys (a title is a name, not a reference).
/// A text with no closed frontmatter is not a ticket and is returned as it is.
/// The same function rewrites a chat card's saved texts, so an Undo still
/// matches the renamed file.
pub fn rekey_ticket_text(text: &str, j: &Journal, component: &str) -> String {
    let (bom, rest) = match text.strip_prefix('\u{feff}') {
        Some(r) => ("\u{feff}", r),
        None => ("", text),
    };
    let mut lines = rest.split_inclusive('\n');
    let Some(first) = lines.next().filter(|l| l.trim() == "---") else { return text.to_string() };
    let mut out = String::with_capacity(text.len());
    out.push_str(bom);
    out.push_str(first);
    let field = |key: &str, s: &str| -> String {
        match key {
            "id" => rewrite_words(s, &|w| own(j, component, w)),
            "depends_on" | "split_from" => rewrite_words(s, &|w| resolve(j, component, w)),
            "roadmap_feature" => rewrite_words(s, &|w| feature(j, w)),
            _ => s.to_string(),
        }
    };
    let mut key = String::new();
    let mut closed = false;
    for line in lines.by_ref() {
        if line.trim() == "---" {
            out.push_str(line);
            closed = true;
            break;
        }
        // A top-level key starts the line; an indented line, a `- item` or a
        // comment continues the key above it.
        let top = line.chars().next().is_some_and(|c| !c.is_whitespace() && c != '-' && c != '#');
        match line.split_once(':').filter(|_| top) {
            Some((k, v)) => {
                key = k.trim().to_string();
                out.push_str(k);
                out.push(':');
                out.push_str(&field(&key, v));
            }
            None if top => {
                key.clear();
                out.push_str(line);
            }
            None => out.push_str(&field(&key, line)),
        }
    }
    if !closed {
        return text.to_string();
    }
    let body: String = lines.collect();
    out.push_str(&rewrite_ids(&body, j, component));
    out
}

/// A ticket's id as its file now says, or, for a file whose frontmatter does
/// not read (or whose bytes are not text), the id the Board gives it (its file
/// stem) through the map.
fn ticket_id_after(text: Option<&str>, path: &Path, j: &Journal, component: &str) -> Option<String> {
    match text.map(crate::stories::parse_story_str) {
        Some(Ok(s)) => Some(s.frontmatter.id),
        _ => {
            let stem = path.file_stem()?.to_string_lossy().into_owned();
            own(j, component, &stem).or(Some(stem))
        }
    }
}

/// One component's tickets: each file's text rewritten in place, then the file
/// renamed to `<new id>.<ext>`. Between the two, the old file name already holds
/// the new id, so at every moment one file holds the ticket and its id is old or
/// new, never both. A name already taken (a second file of one component with
/// the same id) is not overwritten: that file keeps its name. A file whose bytes
/// are not UTF-8 is renamed by its name only, its bytes untouched.
fn tickets(root: &Path, j: &Journal) -> Result<(), String> {
    let comp = comp_key(root);
    let empty = BTreeMap::new();
    let mine = j.tickets.get(&comp).unwrap_or(&empty);
    let dir = crate::config::stories_path(root);
    if !dir.is_dir() {
        return Ok(());
    }
    let stories = crate::stories::parse_stories(dir.to_string_lossy().into_owned())?;
    for s in stories {
        let path = PathBuf::from(&s.file);
        let new = match std::fs::read_to_string(&path) {
            Ok(text) => {
                let new = rekey_ticket_text(&text, j, &comp);
                if new != text {
                    write_atomic(&path, new.as_bytes())?;
                }
                Some(new)
            }
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => None,
            Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
        };
        let Some(id) = ticket_id_after(new.as_deref(), &path, j, &comp) else { continue };
        if !mine.values().any(|v| *v == id) {
            continue;
        }
        let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "md".into());
        rename_if_free(&path, &path.with_file_name(format!("{id}.{ext}")))?;
    }
    Ok(())
}

/// The new id for a file stem that names a ticket (`runtime::sanitize_branch` of its id, or the id).
fn stem_id(j: &Journal, component: &str, stem: &str) -> Option<String> {
    resolve_where(j, component, &|k| {
        k.eq_ignore_ascii_case(stem) || crate::runtime::sanitize_branch(k).eq_ignore_ascii_case(stem)
    })
}

/// `<root>/.mezkaa/answers/<story>.json`: the record's `story` and `with`, then the file's name.
fn answers(root: &Path, j: &Journal) -> Result<(), String> {
    let comp = comp_key(root);
    for p in entries(&root.join(".mezkaa").join("answers"))? {
        if p.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let text = read_text(&p)?;
        let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let new_of = |s: &str| resolve(j, &comp, s);
        let changed = set_json(v.get_mut("story"), &new_of) | set_json_all(v.get_mut("with"), &new_of);
        if changed {
            write_atomic(&p, serde_json::to_string(&v).map_err(|e| e.to_string())?.as_bytes())?;
        }
        if let Some(story) = v.get("story").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) {
            if j.tickets.values().any(|m| m.values().any(|n| n == story)) {
                rename_if_free(&p, &p.with_file_name(format!("{story}.json")))?;
            }
        }
    }
    Ok(())
}

/// The files and folders named after a ticket: `decisions/<id>.md` (the Judge's
/// log; its lines are history and stay), `scope/<id>.json` and the shelved
/// `qc/<id>/`.
fn per_ticket(root: &Path, j: &Journal) -> Result<(), String> {
    let comp = comp_key(root);
    let m = root.join(".mezkaa");
    for (dir, ext) in [(m.join("decisions"), Some("md")), (m.join("scope"), Some("json")), (m.join("qc"), None)] {
        for p in entries(&dir)? {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let stem = match ext {
                Some(x) => match name.strip_suffix(&format!(".{x}")) {
                    Some(s) if p.is_file() => s.to_string(),
                    _ => continue,
                },
                None if p.is_dir() => name.clone(),
                None => continue,
            };
            let Some(new) = stem_id(j, &comp, &stem) else { continue };
            let new_name = match ext {
                Some(x) => format!("{}.{x}", crate::runtime::sanitize_branch(&new)),
                None => crate::runtime::sanitize_branch(&new),
            };
            rename_if_free(&p, &dir.join(new_name))?;
        }
    }
    Ok(())
}

/// Each JSON line of `text` passed to `f`; a line `f` leaves alone, or one that
/// does not read, is kept byte for byte. `None` when nothing changed.
fn rewrite_lines(text: &str, f: &dyn Fn(&mut serde_json::Value) -> bool) -> Result<Option<String>, String> {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let mut v = match serde_json::from_str::<serde_json::Value>(body) {
            Ok(v) => v,
            Err(_) => {
                out.push_str(line);
                continue;
            }
        };
        if f(&mut v) {
            out.push_str(&serde_json::to_string(&v).map_err(|e| e.to_string())?);
            out.push_str(&line[body.len()..]);
            changed = true;
        } else {
            out.push_str(line);
        }
    }
    Ok(changed.then_some(out))
}

fn rewrite_jsonl(path: &Path, f: &dyn Fn(&mut serde_json::Value) -> bool) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    match rewrite_lines(&text, f)? {
        Some(new) => write_atomic(path, new.as_bytes()),
        None => Ok(()),
    }
}

/// `notifications.jsonl`: a notice's `story`, `waits_for` and `unfinished`.
fn notifications(root: &Path, j: &Journal) -> Result<(), String> {
    let comp = comp_key(root);
    let new_of = |s: &str| resolve(j, &comp, s);
    let _g = crate::timeline::notices_guard();
    rewrite_jsonl(&crate::timeline::notifications_path(root), &|v| {
        set_json(v.get_mut("story"), &new_of)
            | set_json_all(v.get_mut("waits_for"), &new_of)
            | set_json_all(v.get_mut("unfinished"), &new_of)
    })
}

/// `timeline/<session>.jsonl`: an event's `story`, and in its detail the
/// `story`, `story_id`, `ticket`, `tickets[].id` and `offer.waits_for`.
fn timelines(root: &Path, j: &Journal) -> Result<(), String> {
    let comp = comp_key(root);
    let new_of = |s: &str| resolve(j, &comp, s);
    for p in entries(&crate::timeline::timeline_dir(root))? {
        if p.extension().is_none_or(|e| e != "jsonl") {
            continue;
        }
        rewrite_jsonl(&p, &|v| {
            let mut ch = set_json(v.get_mut("story"), &new_of);
            if let Some(d) = v.get_mut("detail") {
                ch |= set_json(d.get_mut("story"), &new_of);
                ch |= set_json(d.get_mut("story_id"), &new_of);
                ch |= set_json(d.get_mut("ticket"), &new_of);
                if let Some(serde_json::Value::Array(ts)) = d.get_mut("tickets") {
                    for t in ts {
                        ch |= set_json(t.get_mut("id"), &new_of);
                    }
                }
                if let Some(o) = d.get_mut("offer") {
                    ch |= set_json_all(o.get_mut("waits_for"), &new_of);
                }
            }
            ch
        })?;
    }
    Ok(())
}

/// `dismissed.json`: today only `need:stopped:` and `need:pr:` keys are stored
/// (`dismissable_keys`), which name no ticket; a `need:parked:<id>` key names one.
fn dismissed(root: &Path, j: &Journal) -> Result<(), String> {
    let comp = comp_key(root);
    let _g = crate::timeline::notices_guard();
    let path = crate::timeline::dismissed_path(root);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    let Ok(mut keys) = serde_json::from_str::<Vec<String>>(&text) else { return Ok(()) };
    let mut changed = false;
    for k in &mut keys {
        if let Some(id) = k.strip_prefix("need:parked:") {
            if let Some(n) = resolve(j, &comp, id).filter(|n| n != id) {
                *k = format!("need:parked:{n}");
                changed = true;
            }
        }
    }
    if changed {
        write_atomic(&path, serde_json::to_string(&keys).map_err(|e| e.to_string())?.as_bytes())?;
    }
    Ok(())
}

/// `features/<slug>.json`, a PR's record: its `tickets[].id`.
fn pr_records(root: &Path, j: &Journal) -> Result<(), String> {
    let comp = comp_key(root);
    for p in entries(&root.join(".mezkaa").join("features"))? {
        if p.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let text = read_text(&p)?;
        let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let mut changed = false;
        if let Some(serde_json::Value::Array(ts)) = v.get_mut("tickets") {
            for t in ts {
                changed |= set_json(t.get_mut("id"), &|s| resolve(j, &comp, s));
            }
        }
        if changed {
            write_atomic(&p, serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?.as_bytes())?;
        }
    }
    Ok(())
}

/// The component root a roadmap names by its folder name, when exactly one has it.
fn root_named(roots: &[PathBuf], name: &str) -> Option<String> {
    let hits: Vec<&PathBuf> = roots.iter().filter(|r| crate::chat_turn::folder_name(&comp_key(r)) == name).collect();
    match hits.as_slice() {
        [one] => Some(comp_key(one)),
        _ => None,
    }
}

/// The roadmap's three files in the first component's `.mezkaa/roadmap/`.
/// `roadmap.json`: each feature's `id` and `depends_on`, its `related_tickets`
/// and ticket evidence, an objection's `other`, its drafts' ticket references and
/// texts (they become tickets' bodies) and each `Placed.id` (through the map of the
/// component it names). `generation.json`: the stored draft and challenge.
/// `writing.json`: every feature id it keys or lists, and its stored drafts.
fn roadmap(first: &Path, roots: &[PathBuf], j: &Journal) -> Result<(), String> {
    use crate::roadmap_store as rs;
    let dir = rs::project_dir(first);
    if !dir.is_dir() {
        return Ok(());
    }
    let fc = comp_key(first);
    let fe = |s: &str| feature(j, s);
    let tk = |s: &str| resolve(j, &fc, s);

    let mut r = rs::load_roadmap(&dir)?;
    let before = r.clone();
    for f in &mut r.features {
        set(&mut f.id, &fe);
        set_all(&mut f.depends_on, &fe);
        set_all(&mut f.related_tickets, &tk);
        for e in &mut f.evidence {
            if let crate::roadmap_features::Evidence::Ticket { id, .. } = e {
                set(id, &tk);
            }
        }
        for o in &mut f.objections {
            o.other = rewrite_ids(&o.other, j, &fc);
        }
        let keys: Vec<String> = f.tickets.iter().map(|t| t.key.clone()).collect();
        for t in &mut f.tickets {
            let c = root_named(roots, &t.component).unwrap_or_else(|| fc.clone());
            for d in &mut t.depends_on {
                if !keys.contains(d) {
                    set(d, &|s| resolve(j, &c, s));
                }
            }
            for s in [&mut t.user_story, &mut t.context, &mut t.ui_notes, &mut t.data_contract] {
                *s = rewrite_ids(s, j, &c);
            }
            for s in t.requirements.iter_mut().chain(t.acceptance.iter_mut()) {
                *s = rewrite_ids(s, j, &c);
            }
        }
        for p in &mut f.placed {
            let c = root_named(roots, &p.component).unwrap_or_else(|| fc.clone());
            set(&mut p.id, &|s| resolve(j, &c, s));
        }
    }
    if r != before {
        rs::save_roadmap(&dir, &r)?;
    }

    let mut g = rs::load_generation(&dir)?;
    let before = g.clone();
    for v in [g.draft.as_mut(), g.challenge.as_mut()].into_iter().flatten() {
        set_json_deep(v, &tk);
    }
    if g != before {
        rs::save_generation(&dir, &g)?;
    }

    let mut w = rs::load_writing(&dir)?;
    let before = w.clone();
    set_all(&mut w.features, &fe);
    set_all(&mut w.written, &fe);
    for row in &mut w.rows {
        if row.stage == rs::Stage::Tickets {
            set(&mut row.component, &fe);
        }
    }
    w.notes = std::mem::take(&mut w.notes).into_iter().map(|(k, v)| (fe(&k).unwrap_or(k), v)).collect();
    w.partial = std::mem::take(&mut w.partial)
        .into_iter()
        .map(|(k, mut p)| {
            for v in [p.draft.as_mut(), p.challenge.as_mut()].into_iter().flatten() {
                set_json_deep(v, &tk);
            }
            (fe(&k).unwrap_or(k), p)
        })
        .collect();
    if w != before {
        rs::save_writing(&dir, &w)?;
    }
    Ok(())
}

/// `baseline/stories/`, the per-ticket baseline records: a cache, cleared (spec §4.3).
fn baseline(root: &Path) -> Result<(), String> {
    let dir = root.join(".mezkaa").join("baseline").join("stories");
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{} could not be cleared: {e}", dir.display())),
    }
}

/// Every ticket file of the project as `parse_stories` names it, the form a
/// stored `story_file` takes. Listed before `Db` is locked, so `rekey_sqlite`
/// does no file I/O under the lock.
pub fn story_files(roots: &[PathBuf]) -> std::collections::HashSet<PathBuf> {
    roots
        .iter()
        .map(|r| crate::config::stories_path(r))
        .filter(|d| d.is_dir())
        .filter_map(|d| crate::stories::parse_stories(d.to_string_lossy().into_owned()).ok())
        .flatten()
        .map(|s| PathBuf::from(s.file))
        .collect()
}

/// A stored ticket path after the rename: `<dir>/<id>.<ext>`, only when the old
/// file is gone and that one is there (so a path already new, or one whose file
/// never moved, stays).
fn moved_path(old: &str, id: &str, exists: &dyn Fn(&Path) -> bool) -> Option<String> {
    let p = Path::new(old);
    if old.is_empty() || exists(p) {
        return None;
    }
    let ext = p.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "md".into());
    let cand = p.parent()?.join(format!("{id}.{ext}"));
    (exists(&cand)).then(|| cand.to_string_lossy().into_owned())
}

/// The component (journal key) whose stories folder holds `file`.
fn root_of_file(roots: &[PathBuf], file: &str) -> Option<String> {
    roots
        .iter()
        .find(|r| Path::new(file).starts_with(crate::config::stories_path(r)))
        .map(|r| comp_key(r))
}

fn in_tx(conn: &rusqlite::Connection, f: impl FnOnce(&rusqlite::Connection) -> Result<(), String>) -> Result<(), String> {
    // Dropped without `commit` on an error: rolled back.
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    f(&tx)?;
    tx.commit().map_err(|e| e.to_string())
}

/// The SQLite fields of project `group_id`, one transaction per table:
/// `telegram_alerts.story`; `feedback_rounds.ticket` and `ticket_file`; and the
/// chat's action cards of a component of the project (`story_id`, `story_file`,
/// and the saved texts of a move's or a create's Undo, rewritten as the file
/// was, so they still match it). `exists` answers from a listing made before
/// the caller took the lock.
pub fn rekey_sqlite(
    conn: &rusqlite::Connection,
    group_id: i64,
    roots: &[PathBuf],
    j: &Journal,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<(), String> {
    let e = |e: rusqlite::Error| e.to_string();
    let first = roots.first().map(|r| comp_key(r)).unwrap_or_default();
    in_tx(conn, |c| {
        let rows: Vec<(String, String)> = {
            let mut st = c.prepare("SELECT ref, story FROM telegram_alerts WHERE group_id = ?1").map_err(e)?;
            let it = st.query_map([group_id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(e)?;
            it.collect::<rusqlite::Result<_>>().map_err(e)?
        };
        for (r, mut story) in rows {
            if set(&mut story, &|s| resolve(j, &first, s)) {
                c.execute("UPDATE telegram_alerts SET story = ?2 WHERE ref = ?1", rusqlite::params![r, story]).map_err(e)?;
            }
        }
        Ok(())
    })?;
    in_tx(conn, |c| {
        let rows: Vec<(String, i64, String, String)> = {
            let mut st = c
                .prepare("SELECT slug, n, ticket, ticket_file FROM feedback_rounds WHERE group_id = ?1")
                .map_err(e)?;
            let it = st.query_map([group_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(e)?;
            it.collect::<rusqlite::Result<_>>().map_err(e)?
        };
        for (slug, n, mut ticket, mut file) in rows {
            let comp = root_of_file(roots, &file).unwrap_or_else(|| first.clone());
            let mut ch = set(&mut ticket, &|s| resolve(j, &comp, s));
            if let Some(p) = moved_path(&file, &ticket, exists) {
                file = p;
                ch = true;
            }
            if ch {
                c.execute(
                    "UPDATE feedback_rounds SET ticket = ?4, ticket_file = ?5 WHERE group_id = ?1 AND slug = ?2 AND n = ?3",
                    rusqlite::params![group_id, slug, n, ticket, file],
                )
                .map_err(e)?;
            }
        }
        Ok(())
    })?;
    let keys: Vec<String> = roots.iter().map(|r| comp_key(r)).collect();
    in_tx(conn, |c| {
        let rows: Vec<(i64, String)> = {
            let mut st = c.prepare("SELECT id, actions FROM chat_messages WHERE actions <> '[]'").map_err(e)?;
            let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(e)?;
            it.collect::<rusqlite::Result<_>>().map_err(e)?
        };
        for (id, text) in rows {
            let Ok(mut acts) = serde_json::from_str::<Vec<crate::chat_store::ActionResult>>(&text) else { continue };
            let mut ch = false;
            for a in &mut acts {
                if !keys.contains(&a.component_path) {
                    continue;
                }
                let comp = a.component_path.clone();
                ch |= set(&mut a.story_id, &|s| resolve(j, &comp, s));
                if let Some(p) = moved_path(&a.story_file, &a.story_id, exists) {
                    a.story_file = p;
                    ch = true;
                }
                let texts: Vec<&mut String> = match &mut a.undo {
                    Some(crate::chat_store::Undo::Move { before, after } | crate::chat_store::Undo::Edit { before, after }) => vec![before, after],
                    Some(crate::chat_store::Undo::Create { written }) => vec![written],
                    None => Vec::new(),
                };
                for t in texts {
                    let n = rekey_ticket_text(t, j, &comp);
                    if n != *t {
                        *t = n;
                        ch = true;
                    }
                }
            }
            if ch {
                let json = serde_json::to_string(&acts).map_err(|er| er.to_string())?;
                c.execute("UPDATE chat_messages SET actions = ?2 WHERE id = ?1", rusqlite::params![id, json]).map_err(e)?;
            }
        }
        Ok(())
    })
}

/// The crash marker's `selection` (the ticket ids a crashed run's auto-resume
/// starts), when it is this project's: in `<app data>/active-run.json`.
pub fn rekey_marker(dir: &Path, group_id: i64, roots: &[PathBuf], j: &Journal) -> Result<(), String> {
    let Some(mut run) = crate::incident::peek_active(dir) else { return Ok(()) };
    if run.group_id != group_id {
        return Ok(());
    }
    let first = roots.first().map(|r| comp_key(r)).unwrap_or_default();
    let Some(sel) = run.selection.as_mut() else { return Ok(()) };
    if !set_all(sel, &|s| resolve(j, &first, s)) {
        return Ok(());
    }
    crate::incident::mark_active(dir, &run);
    if crate::incident::peek_active(dir).as_ref() != Some(&run) {
        return Err("the crash marker could not be rewritten".to_string());
    }
    Ok(())
}

// ---- the launch, the wait rule and the guard (spec §4.1, §4.4) -------------

/// What the launch did with one project.
#[derive(Debug, Clone, PartialEq)]
pub enum Launch {
    /// Nothing to rename (already keyed, or no tickets and no roadmap
    /// features), or no first folder to work in.
    Nothing,
    /// Work in flight: the waiting notice is there; the next launch tries again.
    Waits,
    /// Every store renamed, the counter set and the journal removed.
    Renamed,
    /// A step failed: the reason is in the journal (when one could be
    /// written) and in the failed notice; the guard refuses until a launch
    /// finishes the rename.
    Failed(String),
}

/// The waiting notice's words (spec §4.1).
pub fn waiting_text(project: &str, key: &str) -> String {
    format!("Ticket keys: {project} will switch to {key}-n at the next launch after its running tickets finish.")
}

/// The failed notice's words, which are also the guard's (spec §4.4).
pub fn failed_text(project: &str, reason: &str) -> String {
    let reason = reason.trim().trim_end_matches('.');
    format!("Ticket keys for {project} could not be switched: {reason}. Fix it and restart Mezkaa.")
}

/// A pending journal's reason when it holds no error: a launch was cut off
/// between writing it and finishing.
const NOT_FINISHED: &str = "the switch did not finish";

/// The central guard (spec §4.4): the refusal's text while the project whose
/// first component is `root` has a journal, `None` otherwise. Every command
/// that reads or writes a ticket of the project asks it first. A journal that
/// cannot be read refuses too, its reason naming the file; a root that is no
/// folder has none.
pub fn pending(root: &Path) -> Option<String> {
    // A root that is no folder (gone, or a file) holds no journal.
    if !root.is_dir() {
        return None;
    }
    let p = journal_path(root);
    match p.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        _ => {}
    }
    let folder = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match read_journal(root) {
        Ok(None) => None,
        Ok(Some(j)) => {
            let project = if j.project.trim().is_empty() { folder } else { j.project.clone() };
            Some(failed_text(&project, j.error.as_deref().unwrap_or(NOT_FINISHED)))
        }
        Err(e) => Some(failed_text(&folder, &format!("{e} ({})", p.display()))),
    }
}

/// The statuses of a ticket nobody is working on (spec §4.1); an unset one is
/// the backlog. A `split` parent is settled: its phases are checked under their own ids.
const SETTLED: [&str; 6] = ["", "backlog", "ready", "done", "merged", "split"];

/// Whether `branch` names ticket `id` (or its branch form, `runtime::sanitize_branch`):
/// it holds the id, case ignored, with no letter or digit just before it and
/// no digit just after it, so `agent/STORY-1` and `agent/STORY-1-2` name
/// `STORY-1` and `agent/STORY-12` does not.
pub fn branch_names(branch: &str, id: &str) -> bool {
    let b = branch.to_ascii_lowercase();
    let forms = [id.trim().to_ascii_lowercase(), crate::runtime::sanitize_branch(id.trim()).to_ascii_lowercase()];
    forms.iter().filter(|n| !n.is_empty()).any(|needle| {
        let mut from = 0;
        while let Some(i) = b[from..].find(needle.as_str()) {
            let start = from + i;
            let end = start + needle.len();
            let before = b[..start].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
            let after = b[end..].chars().next().is_none_or(|c| !c.is_ascii_digit());
            if before && after {
                return true;
            }
            from = start + b[start..].chars().next().map_or(1, char::len_utf8);
        }
        false
    })
}

/// The local branches of the repository holding `root`; empty when `root` is
/// in no repository; `None` when they could not be listed.
fn local_branches(root: &Path) -> Option<Vec<String>> {
    let inside = crate::git::run_git(root, &["rev-parse".into(), "--is-inside-work-tree".into()]);
    if inside.as_deref() != Ok("true") {
        return Some(Vec::new());
    }
    let out = crate::git::run_git(
        root,
        &["for-each-ref".into(), "--format=%(refname:short)".into(), "refs/heads".into()],
    )
    .ok()?;
    Some(out.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

/// The wait rule (spec §4.1): work is in flight when a component has a
/// folder under `.mezkaa/wt/` (one that cannot be listed counts), or an
/// unfinished ticket (status not backlog, ready, done, merged or split) has a local
/// branch naming its id (`branch_names`), or the branches of a component
/// holding one cannot be listed. A branch of a finished ticket does not count:
/// it keeps its old name, which nothing reads again.
pub fn work_in_flight(roots: &[PathBuf]) -> Result<bool, String> {
    for root in roots {
        match std::fs::read_dir(root.join(".mezkaa").join("wt")) {
            Ok(rd) => {
                if rd.flatten().any(|e| e.path().is_dir()) {
                    return Ok(true);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Ok(true),
        }
    }
    for root in roots {
        let dir = crate::config::stories_path(root);
        if !dir.is_dir() {
            continue;
        }
        let unfinished: Vec<String> = crate::stories::parse_stories(dir.to_string_lossy().into_owned())?
            .into_iter()
            .filter(|s| {
                let st = s.frontmatter.status.as_deref().unwrap_or("").trim().to_lowercase();
                !SETTLED.contains(&st.as_str())
            })
            .map(|s| s.frontmatter.id)
            .filter(|id| !id.trim().is_empty())
            .collect();
        if unfinished.is_empty() {
            continue;
        }
        let Some(branches) = local_branches(root) else { return Ok(true) };
        if unfinished.iter().any(|id| branches.iter().any(|b| branch_names(b, id))) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Every ticket of each component (its root as the journal names it, and its
/// id as the Board reads it: a file that does not read is named by its stem)
/// and the ids of the roadmap's features (the first component's).
fn ids_now(roots: &[PathBuf]) -> Result<(Vec<(String, String)>, Vec<String>), String> {
    let mut tickets = Vec::new();
    for root in roots {
        let dir = crate::config::stories_path(root);
        if !dir.is_dir() {
            continue;
        }
        for s in crate::stories::parse_stories(dir.to_string_lossy().into_owned())? {
            let id = s.frontmatter.id.trim().to_string();
            if !id.is_empty() {
                tickets.push((comp_key(root), id));
            }
        }
    }
    let mut features = Vec::new();
    if let Some(first) = roots.first() {
        let dir = crate::roadmap_store::project_dir(first);
        let r = crate::roadmap_store::load_roadmap(&dir).map_err(|e| format!("{e} (in {})", dir.display()))?;
        features = r.features.into_iter().map(|f| f.id).collect();
    }
    Ok((tickets, features))
}

/// The one-time rename of one project at launch (spec §4.1, §4.4), before
/// anything else reads its ids. A journal already there is finished from
/// itself, whatever the wait rule says (nothing could start while it stood).
/// Otherwise the map is built from the files; nothing to rename leaves the
/// project alone; work in flight posts the waiting notice and changes
/// nothing; else the journal is written (locally excluded) before anything
/// changes. Then `apply`, `set_counter(last_n)` and the journal's removal; on
/// a failure the error is stored in the journal and the failed notice posted.
/// `roots` are the project's components, the first first.
pub fn launch(
    project: &str,
    key: &str,
    roots: &[PathBuf],
    db: &dyn RekeyDb,
    set_counter: &dyn Fn(u32) -> Result<(), String>,
) -> Launch {
    let Some(first) = roots.first() else { return Launch::Nothing };
    if !first.is_dir() {
        return Launch::Nothing;
    }
    let failed = |reason: &str| {
        crate::timeline::notify_keys_failed(first, &failed_text(project, reason));
        Launch::Failed(reason.to_string())
    };
    let mut j = match read_journal(first) {
        Err(e) => return failed(&format!("{e} ({})", journal_path(first).display())),
        Ok(Some(j)) => j,
        Ok(None) => {
            let (tickets, features) = match ids_now(roots) {
                Ok(x) => x,
                Err(e) => return failed(&e),
            };
            let (tickets, features, last_n) = build_map(key, &tickets, &features);
            if tickets.values().all(|m| m.is_empty()) && features.is_empty() {
                return Launch::Nothing;
            }
            match work_in_flight(roots) {
                Ok(false) => {}
                Ok(true) => {
                    crate::timeline::notify_keys_waiting(first, &waiting_text(project, key));
                    return Launch::Waits;
                }
                Err(e) => return failed(&e),
            }
            let j = Journal { key: key.to_string(), project: project.to_string(), tickets, features, last_n, error: None };
            crate::git::exclude_locally(first, &format!(".mezkaa/{JOURNAL}"));
            crate::git::exclude_locally(first, &format!(".mezkaa/{JOURNAL}.tmp"));
            if let Err(e) = write_journal(first, &j) {
                // Nothing changed yet; a journal half written is a temporary file.
                return failed(&e);
            }
            j
        }
    };
    if j.project.trim().is_empty() {
        j.project = project.to_string();
    }
    let done = apply(roots, &j, db).and_then(|()| set_counter(j.last_n)).and_then(|()| clear_journal(first));
    match done {
        Ok(()) => Launch::Renamed,
        Err(e) => {
            j.error = Some(e.clone());
            if let Err(w) = write_journal(first, &j) {
                eprintln!("[mezkaa] ticket keys: the journal's error could not be stored: {w}");
            }
            failed(&e)
        }
    }
}

#[cfg(test)]
mod apply_tests {
    use super::*;
    use crate::chat_store::{self, ActionResult, Undo};
    use crate::roadmap_features::{
        Decision, Evidence, Feature, Horizon, Kind, Objection, ObjectionKind, Placed, Priority, Roadmap,
    };
    use crate::roadmap_store::{self, Generation, Partial, Row, RowState, Stage, Writing};
    use crate::roadmap_tickets::{TicketDraft, TicketType};
    use rusqlite::Connection;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const G: i64 = 7;
    static SEQ: AtomicUsize = AtomicUsize::new(0);

    struct TestDb {
        conn: Mutex<Connection>,
        data: PathBuf,
    }

    /// As `AppRekeyDb`: the story files listed first, then SQLite under its lock, then the marker.
    impl RekeyDb for TestDb {
        fn rekey(&self, roots: &[PathBuf], j: &Journal) -> Result<(), String> {
            let files = story_files(roots);
            {
                let c = self.conn.lock().unwrap();
                rekey_sqlite(&c, G, roots, j, &|p| files.contains(p))?;
            }
            rekey_marker(&self.data, G, roots, j)
        }
    }

    struct Fx {
        base: PathBuf,
        a: PathBuf,
        b: PathBuf,
        db: TestDb,
        j: Journal,
    }

    impl Fx {
        fn roots(&self) -> Vec<PathBuf> {
            vec![self.a.clone(), self.b.clone()]
        }
        fn ka(&self) -> String {
            self.a.to_string_lossy().into_owned()
        }
        fn kb(&self) -> String {
            self.b.to_string_lossy().into_owned()
        }
        fn apply(&self) -> Result<(), String> {
            apply(&self.roots(), &self.j, &self.db)
        }
        fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
            self.db.conn.lock().unwrap()
        }
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn put(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    fn story(id: &str, extra: &str, body: &str) -> String {
        format!("---\nid: {id}\ntitle: T {id}\nstatus: ready\n{extra}---\n\n{body}\n")
    }

    fn st(root: &Path, file: &str) -> PathBuf {
        crate::config::stories_path(root).join(file)
    }

    fn mz(root: &Path) -> PathBuf {
        root.join(".mezkaa")
    }

    const STORY_2_CRLF: &str = "\u{feff}---\r\nid: STORY-2\r\ntitle: Two\r\nstatus: needs_human\r\n---\r\n\r\nCRLF body mentions STORY-1.\r\n";

    fn feature(id: &str, title: &str) -> Feature {
        Feature {
            id: id.into(),
            title: title.into(),
            kind: Kind::Feature,
            what: "w".into(),
            why: "y".into(),
            evidence: Vec::new(),
            builds_on: Vec::new(),
            priority: Priority::Should,
            size: crate::roadmap::Size::S,
            impact: crate::roadmap::Level::Medium,
            horizon: Horizon::Now,
            components: Vec::new(),
            depends_on: Vec::new(),
            related_tickets: Vec::new(),
            decision: Decision::Kept,
            yours: Vec::new(),
            by_user: false,
            fresh: false,
            objections: Vec::new(),
            exists_warning: false,
            tickets: Vec::new(),
            tickets_left_out: Vec::new(),
            tickets_note: String::new(),
            tickets_failed: String::new(),
            tickets_unchallenged: false,
            placed: Vec::new(),
        }
    }

    fn draft(key: &str, component: &str, deps: &[&str], context: &str) -> TicketDraft {
        TicketDraft {
            key: key.into(),
            title: format!("Draft {key}"),
            ticket_type: TicketType::Feature,
            component: component.into(),
            estimate: crate::roadmap::Size::S,
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            user_story: "As a user".into(),
            context: context.into(),
            requirements: vec!["needs STORY-1".into()],
            acceptance: Vec::new(),
            references: Vec::new(),
            ui_notes: String::new(),
            data_contract: String::new(),
            large: false,
            edited: false,
            design_links: Vec::new(),
        }
    }

    fn card(kind: &str, comp: &Path, id: &str, file: &Path, undo: Option<Undo>) -> ActionResult {
        ActionResult {
            kind: kind.into(),
            ok: true,
            line: format!("Moved {id} \"x\" to Ready"),
            story_id: id.into(),
            story_file: file.to_string_lossy().into_owned(),
            component_path: comp.to_string_lossy().into_owned(),
            undo,
            undone: false,
            note: None,
        }
    }

    /// Two components, `a` (first) and `b`, holding a ticket of every shape and
    /// every store that names one; the journal built by `build_map`.
    fn fixture(tag: &str) -> Fx {
        let base = std::env::temp_dir().join(format!(
            "mezkaa-rekey-apply-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        fixture_at(base)
    }

    fn fixture_at(base: PathBuf) -> Fx {
        let a = base.join("app");
        let b = base.join("cli");
        let data = base.join("data");

        // Tickets.
        put(&st(&a, "STORY-1.md"), &story("STORY-1", "roadmap_feature: f-1\ndepends_on: [STORY-2, STORY-3]\n", "After STORY-2 and f-2; not STORY-10 or XSTORY-2."));
        put(&st(&a, "STORY-2.md"), STORY_2_CRLF);
        put(&st(&a, "STORY-2-P1.md"), &story("STORY-2-P1", "split_from: STORY-2\ndepends_on:\n  - STORY-1\n  - \"login-fix\"\n", "Phase."));
        put(&st(&a, "login-fix.md"), &story("login-fix", "", "Typed by hand."));
        put(&st(&a, "TIDE-50.md"), &story("TIDE-50", "", "Already keyed; mentions STORY-99."));
        put(&st(&b, "STORY-1.md"), &story("STORY-1", "roadmap_feature: f-2\ndepends_on: [STORY-3]\n", "Mine is STORY-3."));
        put(&st(&b, "STORY-3.md"), &story("STORY-3", "", "B three."));

        let ka = a.to_string_lossy().into_owned();
        let kb = b.to_string_lossy().into_owned();
        let ts: Vec<(String, String)> = [
            (&ka, "STORY-1"), (&ka, "STORY-2"), (&ka, "STORY-2-P1"), (&ka, "login-fix"), (&ka, "TIDE-50"),
            (&kb, "STORY-1"), (&kb, "STORY-3"),
        ]
        .iter()
        .map(|(c, i)| (c.to_string(), i.to_string()))
        .collect();
        let (tickets, features, last_n) = build_map("TIDE", &ts, &["f-1".into(), "f-2".into()]);
        let j = Journal { key: "TIDE".into(), project: "Tidepool".into(), tickets, features, last_n, error: None };

        // The roadmap, in the first component.
        let rd = roadmap_store::project_dir(&a);
        let mut f1 = feature("f-1", "Sorting");
        f1.depends_on = vec!["f-2".into()];
        f1.related_tickets = vec!["STORY-3".into()];
        f1.evidence = vec![Evidence::Ticket { id: "STORY-2".into(), title: "Two".into() }];
        f1.objections = vec![Objection {
            kind: ObjectionKind::Duplicates,
            munazir: "m".into(),
            paths: Vec::new(),
            other: "STORY-2".into(),
            answer: "no".into(),
        }];
        f1.tickets = vec![draft("a", "app", &[], "x"), draft("b", "app", &["a", "STORY-2"], "after STORY-2")];
        f1.placed = vec![Placed { key: "a".into(), id: "STORY-1".into(), component: "app".into(), title: "T".into() }];
        let mut f2 = feature("f-2", "Export");
        f2.placed = vec![Placed { key: "a".into(), id: "STORY-1".into(), component: "cli".into(), title: "T".into() }];
        let r = Roadmap { features: vec![f1, f2], next_n: 3, ..Roadmap::default() };
        roadmap_store::save_roadmap(&rd, &r).unwrap();
        let g = Generation {
            draft: Some(serde_json::json!({"features": [{"key": "k", "depends_on": ["f-1"], "related_tickets": ["STORY-3"]}]})),
            challenge: Some(serde_json::json!({"opinions": [{"key": "k", "duplicates": "f-2"}]})),
            ..Generation::default()
        };
        roadmap_store::save_generation(&rd, &g).unwrap();
        let row = |c: &str, stage: Stage| Row { stage, component: c.into(), label: "l".into(), engine: "e".into(), state: RowState::Waiting };
        let w = Writing {
            features: vec!["f-1".into()],
            notes: [("f-1".to_string(), "note".to_string())].into(),
            rows: vec![row("f-1", Stage::Tickets), row("f-2", Stage::Study)],
            partial: [("f-1".to_string(), Partial {
                prompt: "p".into(),
                draft: Some(serde_json::json!({"tickets": [{"key": "a", "depends_on": ["STORY-2"]}]})),
                challenge: None,
                challenge_failed: None,
            })]
            .into(),
            written: vec!["f-1".into()],
            ..Writing::default()
        };
        roadmap_store::save_writing(&rd, &w).unwrap();

        // Answers, decisions, scope, QC, PR records, baseline.
        put(&mz(&a).join("answers").join("STORY-2.json"), r#"{"story":"STORY-2","notice_id":"n1","kind":{"kind":"retry"},"note":null,"allow_path":null,"from":"app","ts_ms":1,"state":"waiting","with":["STORY-2-P1"]}"#);
        put(&mz(&a).join("answers").join("STORY-9.json"), r#"{"story":"STORY-9","notice_id":"n0","kind":{"kind":"retry"},"note":null,"allow_path":null,"from":"app","ts_ms":0,"state":"waiting","with":[]}"#);
        put(&mz(&a).join("decisions").join("STORY-2.md"), "Q: which? → A (assumption)\n");
        put(&mz(&b).join("decisions").join("STORY-1.md"), "Q: b? → B (assumption)\n");
        put(&mz(&a).join("scope").join("STORY-2.json"), r#"{"kept":[],"removed":[]}"#);
        put(&mz(&a).join("qc").join("STORY-1").join("1").join("shot.png"), "png");
        put(&mz(&a).join("features").join("sorting.json"), r#"{"component":"app","repo":"o/r","url":"https://github.com/o/r/pull/1","base":"main","incomplete":false,"tickets":[{"id":"STORY-1","title":"One"},{"id":"STORY-2","title":"Two","parked":"x"}]}"#);
        put(&mz(&a).join("features").join("sorting.branch"), "feature/sorting\nrefs/remotes/origin/main\n");
        put(&mz(&a).join("baseline").join("stories").join("STORY-1.json"), "{}");
        put(&mz(&a).join("baseline").join("abc-0000000000000001.json"), "{}");

        // Notices, the timeline, the dismissed list.
        let notices = [
            r#"{"id":"1-0","ts_ms":1,"story":"STORY-2","title":"Two","reason":"r","tried":[],"options":[],"read":false,"kind":"parked","waits_for":["STORY-3"]}"#,
            "not json at all",
            r#"{"id":"2-0","ts_ms":2,"story":"","title":"Stopped","reason":"r","tried":[],"options":[],"read":false,"kind":"run_stopped","unfinished":["STORY-1","STORY-9"]}"#,
        ];
        put(&mz(&a).join("notifications.jsonl"), &format!("{}\n", notices.join("\n")));
        let tl = [
            r#"{"ts_ms":1,"kind":"parked","story":"STORY-2","engine":null,"detail":{"kind":"parked","story":"STORY-2","offer":{"allow_path":null,"engines":[],"waits_for":["STORY-3"]}}}"#,
            r#"{"ts_ms":2,"kind":"agent_started","story":"STORY-1","engine":"claude","detail":{"run_id":"r1","story_id":"STORY-1","engine":"claude","kind":"started","branch":"agent/STORY-1"}}"#,
            r#"{"ts_ms":3,"kind":"pr_opened","story":null,"engine":null,"detail":{"kind":"pr_opened","tickets":[{"id":"STORY-1","title":"One"}]}}"#,
            r#"{"ts_ms":4,"kind":"feedback_sent","story":"STORY-1","engine":null,"detail":{"feature":"Sorting","round":1,"ticket":"STORY-1"}}"#,
            r#"{"ts_ms":5,"kind":"session_end","story":null,"engine":null,"detail":{"reason":"STORY-1 done"}}"#,
        ];
        put(&mz(&a).join("timeline").join("20261208-000000.jsonl"), &format!("{}\n", tl.join("\n")));
        put(&mz(&a).join("dismissed.json"), r#"["need:stopped:run1","need:pr:story-1:run1:5","need:parked:STORY-2"]"#);

        // SQLite and the crash marker.
        let conn = Connection::open_in_memory().unwrap();
        crate::db::migrate(&conn).unwrap();
        conn.execute("INSERT INTO project_groups (id, name) VALUES (?1, 'Tidepool')", [G]).unwrap();
        for (r, g, story) in [("r1", G, "STORY-2"), ("r2", G, "STORY-9"), ("r3", G + 1, "STORY-2")] {
            conn.execute(
                "INSERT INTO telegram_alerts (ref, group_id, notice_id, story, kind, sent_ms) VALUES (?1, ?2, 'n', ?3, 'parked', 1)",
                rusqlite::params![r, g, story],
            )
            .unwrap();
        }
        for (g, slug, ticket, file) in [
            (G, "sorting", "STORY-1", st(&b, "STORY-1.md")),
            (G, "export", "STORY-1", st(&a, "STORY-1.md")),
            (G + 1, "other", "STORY-1", st(&a, "STORY-1.md")),
        ] {
            conn.execute(
                "INSERT INTO feedback_rounds (group_id, slug, n, ticket, ticket_file, sent_ms) VALUES (?1, ?2, 1, ?3, ?4, 1)",
                rusqlite::params![g, slug, ticket, file.to_string_lossy()],
            )
            .unwrap();
        }
        let chat = chat_store::create_chat(&conn, Some(G), 1).unwrap();
        let m = chat_store::add_message(&conn, chat.id, "mohawer", "Moved STORY-1.", "claude", "complete", 1).unwrap();
        let before = story("STORY-1", "roadmap_feature: f-1\ndepends_on: [STORY-2, STORY-3]\n", "Before.");
        let after = read(&st(&a, "STORY-1.md"));
        let b3 = read(&st(&b, "STORY-3.md"));
        chat_store::set_actions(
            &conn,
            m.id,
            &[
                card("move", &a, "STORY-1", &st(&a, "STORY-1.md"), Some(Undo::Move { before, after })),
                card("create", &b, "STORY-3", &st(&b, "STORY-3.md"), Some(Undo::Create { written: b3 })),
                card("move", &base.join("elsewhere"), "STORY-1", &base.join("elsewhere/x.md"), None),
            ],
        )
        .unwrap();
        crate::incident::mark_active(
            &data,
            &crate::incident::ActiveRun {
                group_id: G,
                session: "s".into(),
                started_ms: 1,
                resumed: false,
                selection: Some(vec!["STORY-1".into(), "STORY-3".into(), "STORY-9".into()]),
            },
        );

        Fx { base, a, b, db: TestDb { conn: Mutex::new(conn), data }, j }
    }

    /// Every file under the fixture (path -> bytes) and every SQLite row it uses.
    fn snapshot(fx: &Fx) -> (BTreeMap<String, Vec<u8>>, Vec<String>) {
        fn walk(dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.insert(p.to_string_lossy().into_owned(), std::fs::read(&p).unwrap());
                }
            }
        }
        let mut files = BTreeMap::new();
        walk(&fx.base, &mut files);
        let c = fx.conn();
        let mut rows = Vec::new();
        for sql in [
            "SELECT ref || '|' || group_id || '|' || story FROM telegram_alerts ORDER BY ref",
            "SELECT group_id || '|' || slug || '|' || ticket || '|' || ticket_file FROM feedback_rounds ORDER BY group_id, slug",
            "SELECT id || '|' || actions FROM chat_messages ORDER BY id",
        ] {
            let mut s = c.prepare(sql).unwrap();
            rows.extend(s.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()));
        }
        (files, rows)
    }

    fn ids_of(root: &Path) -> Vec<(String, String, crate::stories::ParsedStory)> {
        crate::stories::parse_stories(crate::config::stories_path(root).to_string_lossy().into_owned())
            .unwrap()
            .into_iter()
            .map(|s| {
                let name = Path::new(&s.file).file_name().unwrap().to_string_lossy().into_owned();
                (s.frontmatter.id.clone(), name, s)
            })
            .collect()
    }

    #[test]
    fn the_fixture_map() {
        let fx = fixture("map");
        let a = &fx.j.tickets[&fx.ka()];
        let b = &fx.j.tickets[&fx.kb()];
        assert_eq!(a["STORY-1"], "TIDE-1");
        assert_eq!(a["STORY-2"], "TIDE-2");
        assert_eq!(a["STORY-2-P1"], "TIDE-2-P1");
        assert_eq!(a["login-fix"], "TIDE-51");
        assert_eq!(b["STORY-1"], "TIDE-52");
        assert_eq!(b["STORY-3"], "TIDE-3");
        assert_eq!(fx.j.features["f-1"], "TIDE-53");
        assert_eq!(fx.j.features["f-2"], "TIDE-54");
    }

    #[test]
    fn every_reference_resolves() {
        let fx = fixture("resolves");
        fx.apply().unwrap();
        let (a, b) = (&fx.a, &fx.b);

        // Tickets: each file is <id>.md, and every link names a ticket that exists.
        let ta = ids_of(a);
        let tb = ids_of(b);
        let mut ids_a: Vec<String> = ta.iter().map(|t| t.0.clone()).collect();
        ids_a.sort();
        assert_eq!(ids_a, ["TIDE-1", "TIDE-2", "TIDE-2-P1", "TIDE-50", "TIDE-51"]);
        let mut ids_b: Vec<String> = tb.iter().map(|t| t.0.clone()).collect();
        ids_b.sort();
        assert_eq!(ids_b, ["TIDE-3", "TIDE-52"]);
        let all: Vec<String> = ids_a.iter().chain(&ids_b).cloned().collect();
        let feats = ["TIDE-53", "TIDE-54"];
        for (id, name, s) in ta.iter().chain(&tb) {
            assert!(s.error.is_none(), "{name}: {:?}", s.error);
            assert_eq!(name, &format!("{id}.md"));
            for d in &s.frontmatter.depends_on {
                assert!(all.contains(d), "{id} depends on {d}");
            }
            if let Some(p) = &s.frontmatter.split_from {
                assert!(all.contains(p), "{id} split from {p}");
            }
            if let Some(f) = &s.frontmatter.roadmap_feature {
                assert!(feats.contains(&f.as_str()), "{id} from {f}");
            }
        }
        let one = read(&st(a, "TIDE-1.md"));
        assert!(one.contains("depends_on: [TIDE-2, TIDE-3]"), "{one}");
        assert!(one.contains("roadmap_feature: TIDE-53"), "{one}");
        assert!(one.contains("After TIDE-2 and TIDE-54; not STORY-10 or XSTORY-2."), "{one}");
        assert_eq!(
            read(&st(a, "TIDE-2.md")),
            "\u{feff}---\r\nid: TIDE-2\r\ntitle: Two\r\nstatus: needs_human\r\n---\r\n\r\nCRLF body mentions TIDE-1.\r\n",
            "BOM and CRLF kept byte for byte"
        );
        assert!(read(&st(a, "TIDE-2-P1.md")).contains("split_from: TIDE-2\ndepends_on:\n  - TIDE-1\n  - \"TIDE-51\"\n"));
        assert!(read(&st(b, "TIDE-52.md")).contains("depends_on: [TIDE-3]"), "own component's STORY-3");
        assert!(read(&st(b, "TIDE-52.md")).contains("Mine is TIDE-3."));
        for old in ["STORY-1.md", "STORY-2.md", "STORY-2-P1.md", "login-fix.md"] {
            assert!(!st(a, old).exists(), "{old} is gone");
        }

        // The roadmap.
        let rd = roadmap_store::project_dir(a);
        let r = roadmap_store::load_roadmap(&rd).unwrap();
        let f1 = &r.features[0];
        assert_eq!(f1.id, "TIDE-53");
        assert_eq!(f1.depends_on, ["TIDE-54"]);
        assert_eq!(f1.related_tickets, ["TIDE-3"]);
        assert_eq!(f1.evidence, [Evidence::Ticket { id: "TIDE-2".into(), title: "Two".into() }]);
        assert_eq!(f1.objections[0].other, "TIDE-2");
        assert_eq!(f1.tickets[1].depends_on, ["a", "TIDE-2"], "a draft key stays");
        assert_eq!(f1.tickets[1].context, "after TIDE-2");
        assert_eq!(f1.tickets[1].requirements, ["needs TIDE-1"]);
        assert_eq!(f1.placed[0].id, "TIDE-1", "Placed in app");
        assert_eq!(r.features[1].id, "TIDE-54");
        assert_eq!(r.features[1].placed[0].id, "TIDE-52", "Placed in cli: its own STORY-1");
        for f in &r.features {
            for p in &f.placed {
                let root = if p.component == "app" { a } else { b };
                assert!(st(root, &format!("{}.md", p.id)).exists(), "placed {} in {}", p.id, p.component);
            }
        }
        assert_eq!(r.next_n, 3, "the old counter is left");
        let g = roadmap_store::load_generation(&rd).unwrap();
        assert_eq!(g.draft.unwrap()["features"][0], serde_json::json!({"key": "k", "depends_on": ["TIDE-53"], "related_tickets": ["TIDE-3"]}));
        assert_eq!(g.challenge.unwrap()["opinions"][0]["duplicates"], "TIDE-54");
        let w = roadmap_store::load_writing(&rd).unwrap();
        assert_eq!(w.features, ["TIDE-53"]);
        assert_eq!(w.notes.keys().collect::<Vec<_>>(), ["TIDE-53"]);
        assert_eq!(w.rows[0].component, "TIDE-53");
        assert_eq!(w.rows[1].component, "f-2", "a study row names a component, not a feature");
        assert_eq!(w.partial.keys().collect::<Vec<_>>(), ["TIDE-53"]);
        assert_eq!(w.partial["TIDE-53"].draft.as_ref().unwrap()["tickets"][0]["depends_on"][0], "TIDE-2");
        assert_eq!(w.written, ["TIDE-53"]);

        // Answers, decisions, scope, QC, PR records.
        let ans: serde_json::Value = serde_json::from_str(&read(&mz(a).join("answers").join("TIDE-2.json"))).unwrap();
        assert_eq!((ans["story"].as_str(), ans["with"][0].as_str()), (Some("TIDE-2"), Some("TIDE-2-P1")));
        assert!(!mz(a).join("answers").join("STORY-2.json").exists());
        assert_eq!(read(&mz(a).join("decisions").join("TIDE-2.md")), "Q: which? → A (assumption)\n");
        assert!(mz(b).join("decisions").join("TIDE-52.md").exists(), "cli's own STORY-1");
        assert!(mz(a).join("scope").join("TIDE-2.json").exists());
        assert!(mz(a).join("qc").join("TIDE-1").join("1").join("shot.png").exists());
        let pr: serde_json::Value = serde_json::from_str(&read(&mz(a).join("features").join("sorting.json"))).unwrap();
        assert_eq!((pr["tickets"][0]["id"].as_str(), pr["tickets"][1]["id"].as_str()), (Some("TIDE-1"), Some("TIDE-2")));
        assert_eq!(pr["tickets"][1]["parked"], "x");

        // Notices, timeline, dismissed.
        let n = read(&mz(a).join("notifications.jsonl"));
        let lines: Vec<&str> = n.lines().collect();
        let n0: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!((n0["story"].as_str(), n0["waits_for"][0].as_str()), (Some("TIDE-2"), Some("TIDE-3")));
        assert_eq!(lines[1], "not json at all");
        let n2: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(n2["unfinished"], serde_json::json!(["TIDE-1", "STORY-9"]));
        let parsed = crate::timeline::list_notifications(a);
        assert_eq!(parsed.len(), 2, "the notices still read");
        let t = crate::timeline::read(a, "20261208-000000");
        assert_eq!(t.len(), 5);
        assert_eq!(t[0].story.as_deref(), Some("TIDE-2"));
        assert_eq!(t[0].detail["story"], "TIDE-2");
        assert_eq!(t[0].detail["offer"]["waits_for"][0], "TIDE-3");
        assert_eq!(t[1].story.as_deref(), Some("TIDE-1"));
        assert_eq!(t[1].detail["story_id"], "TIDE-1");
        assert_eq!(t[1].detail["branch"], "agent/STORY-1", "branches keep their names");
        assert_eq!(t[2].detail["tickets"][0]["id"], "TIDE-1");
        assert_eq!(t[3].detail["ticket"], "TIDE-1");
        assert_eq!(t[4].detail["reason"], "STORY-1 done", "prose is left");
        assert_eq!(
            crate::timeline::dismissed(a),
            ["need:stopped:run1", "need:pr:story-1:run1:5", "need:parked:TIDE-2"]
        );

        // SQLite.
        let c = fx.conn();
        let alert = |r: &str| c.query_row("SELECT story FROM telegram_alerts WHERE ref = ?1", [r], |x| x.get::<_, String>(0)).unwrap();
        assert_eq!((alert("r1"), alert("r2"), alert("r3")), ("TIDE-2".into(), "STORY-9".into(), "STORY-2".into()));
        let round = |g: i64, slug: &str| {
            c.query_row("SELECT ticket, ticket_file FROM feedback_rounds WHERE group_id = ?1 AND slug = ?2", rusqlite::params![g, slug], |x| {
                Ok((x.get::<_, String>(0)?, x.get::<_, String>(1)?))
            })
            .unwrap()
        };
        assert_eq!(round(G, "sorting"), ("TIDE-52".into(), st(b, "TIDE-52.md").to_string_lossy().into_owned()));
        assert_eq!(round(G, "export"), ("TIDE-1".into(), st(a, "TIDE-1.md").to_string_lossy().into_owned()));
        assert_eq!(round(G + 1, "other").0, "STORY-1", "another project's round is left");
        let chat_id: i64 = c.query_row("SELECT id FROM chat_sessions", [], |x| x.get(0)).unwrap();
        let msgs = chat_store::messages(&c, chat_id).unwrap();
        let acts = &msgs[0].actions;
        assert_eq!(msgs[0].text, "Moved STORY-1.", "chat prose is left");
        assert_eq!((acts[0].story_id.as_str(), acts[0].story_file.as_str()), ("TIDE-1", st(a, "TIDE-1.md").to_str().unwrap()));
        assert_eq!(acts[0].line, "Moved STORY-1 \"x\" to Ready", "the card's sentence is prose");
        match &acts[0].undo {
            Some(Undo::Move { before, after }) => {
                assert_eq!(after, &read(&st(a, "TIDE-1.md")), "a move's Undo still matches the file");
                assert!(before.contains("id: TIDE-1\n") && before.contains("depends_on: [TIDE-2, TIDE-3]"), "{before}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!((acts[1].story_id.as_str(), acts[1].story_file.as_str()), ("TIDE-3", st(b, "TIDE-3.md").to_str().unwrap()));
        assert_eq!(acts[1].undo, Some(Undo::Create { written: read(&st(b, "TIDE-3.md")) }), "a create's Undo still matches");
        assert_eq!(acts[2].story_id, "STORY-1", "a card of a folder outside the project is left");
        drop(c);
        let m = crate::incident::peek_active(&fx.db.data).unwrap();
        assert_eq!(m.selection.unwrap(), ["TIDE-1", "TIDE-3", "STORY-9"]);
    }

    #[test]
    fn edit_undo_texts_are_rekeyed() {
        let fx = fixture("editundo");
        let (a, _b) = (&fx.a, &fx.b);
        let before = story("STORY-1", "depends_on: [STORY-2]\n", "Before.");
        let after = story("STORY-1", "depends_on: [STORY-2]\n", "After.");
        {
            let c = fx.conn();
            let chat_id: i64 = c.query_row("SELECT id FROM chat_sessions", [], |x| x.get(0)).unwrap();
            let m = chat_store::add_message(&c, chat_id, "mohawer", "Edited STORY-1.", "claude", "complete", 2).unwrap();
            chat_store::set_actions(
                &c,
                m.id,
                &[card("edit", a, "STORY-1", &st(a, "STORY-1.md"), Some(Undo::Edit { before, after }))],
            )
            .unwrap();
        }
        fx.apply().unwrap();
        let c = fx.conn();
        let chat_id: i64 = c.query_row("SELECT id FROM chat_sessions", [], |x| x.get(0)).unwrap();
        let msgs = chat_store::messages(&c, chat_id).unwrap();
        let card = &msgs.last().unwrap().actions[0];
        assert_eq!(card.story_id, "TIDE-1");
        match &card.undo {
            Some(Undo::Edit { before, after }) => {
                for t in [before, after] {
                    assert!(t.contains("id: TIDE-1\n") && t.contains("depends_on: [TIDE-2]"), "{t}");
                    assert!(!t.contains("id: STORY") && !t.contains("[STORY"), "{t}");
                }
                assert!(before.contains("Before.") && after.contains("After."));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn apply_twice_changes_nothing() {
        let fx = fixture("twice");
        fx.apply().unwrap();
        let once = snapshot(&fx);
        fx.apply().unwrap();
        assert_eq!(snapshot(&fx), once);
        assert!(!once.0.keys().any(|k| k.ends_with(".rekey.tmp")), "no temporary file is left");
    }

    #[test]
    fn apply_removes_stray_temporary_files() {
        let fx = fixture("stray");
        let strays = [
            st(&fx.a, "STORY-1.md.rekey.tmp"),
            mz(&fx.a).join("rekey.json.rekey.tmp"),
            crate::roadmap_store::project_dir(&fx.a).join("roadmap.json.rekey.tmp"),
            st(&fx.b, "x.md.rekey.tmp"),
        ];
        for p in &strays {
            put(p, "half");
        }
        let keep = st(&fx.a, "notes.txt");
        put(&keep, "mine");
        fx.apply().unwrap();
        for p in &strays {
            assert!(!p.exists(), "{} is removed", p.display());
        }
        assert!(keep.exists(), "other files stay");
    }

    #[test]
    fn apply_resumes_after_a_cut() {
        let base = std::env::temp_dir().join(format!("mezkaa-rekey-apply-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let whole = {
            let fx = fixture_at(base.clone());
            fx.apply().unwrap();
            snapshot(&fx)
        };
        let _ = std::fs::remove_dir_all(&base);
        let steps = {
            let fx = fixture_at(base.clone());
            apply_until(&fx.roots(), &fx.j, &fx.db, usize::MAX).unwrap()
        };
        assert!(steps > 10, "{steps} steps");
        for cut in 0..steps {
            let _ = std::fs::remove_dir_all(&base);
            let fx = fixture_at(base.clone());
            apply_until(&fx.roots(), &fx.j, &fx.db, cut).unwrap();
            fx.apply().unwrap();
            assert_eq!(snapshot(&fx), whole, "cut after step {cut}");
        }
        // A cut inside a ticket's step: its text rewritten, its file not yet renamed.
        let _ = std::fs::remove_dir_all(&base);
        let fx = fixture_at(base.clone());
        let p = st(&fx.b, "STORY-1.md");
        std::fs::write(&p, rekey_ticket_text(&read(&p), &fx.j, &fx.kb())).unwrap();
        fx.apply().unwrap();
        assert_eq!(snapshot(&fx), whole, "cut between a ticket's rewrite and its rename");
    }

    #[test]
    fn baseline_cache_cleared() {
        let fx = fixture("baseline");
        fx.apply().unwrap();
        assert!(!mz(&fx.a).join("baseline").join("stories").exists());
        assert!(mz(&fx.a).join("baseline").join("abc-0000000000000001.json").exists(), "a base's cache is kept");
    }

    #[test]
    fn unknown_ids_left_alone() {
        let fx = fixture("unknown");
        let keyed = read(&st(&fx.a, "TIDE-50.md"));
        let stray = read(&mz(&fx.a).join("answers").join("STORY-9.json"));
        fx.apply().unwrap();
        assert_eq!(read(&st(&fx.a, "TIDE-50.md")), keyed, "a keyed ticket, mentioning an unknown id, is untouched");
        assert_eq!(read(&mz(&fx.a).join("answers").join("STORY-9.json")), stray);
        let c = fx.conn();
        let s: String = c.query_row("SELECT story FROM telegram_alerts WHERE ref = 'r2'", [], |x| x.get(0)).unwrap();
        assert_eq!(s, "STORY-9");
    }

    #[test]
    fn ambiguous_reference_is_left() {
        // STORY-1 is in app and cli; a third component naming it cannot tell which.
        let fx = fixture("ambiguous");
        let c = fx.base.join("web");
        let mut j = fx.j.clone();
        j.tickets.insert(c.to_string_lossy().into_owned(), BTreeMap::new());
        let text = story("TIDE-60", "depends_on: [STORY-1, STORY-3]\n", "STORY-1");
        assert_eq!(
            rekey_ticket_text(&text, &j, &c.to_string_lossy()),
            story("TIDE-60", "depends_on: [STORY-1, TIDE-3]\n", "STORY-1")
        );
    }

    #[test]
    fn ticket_text_only_where_ids_live() {
        let fx = fixture("text");
        let ka = fx.ka();
        // A title or another key mentioning an id is prose; a nested `id:` is not the ticket's.
        let text = "---\nid: STORY-1\ntitle: Fix STORY-2\nsource:\n  id: STORY-2\nroadmap_feature: \"f-1\"\nsplit_from: STORY-2\n---\nSee STORY-2.";
        assert_eq!(
            rekey_ticket_text(text, &fx.j, &ka),
            "---\nid: TIDE-1\ntitle: Fix STORY-2\nsource:\n  id: STORY-2\nroadmap_feature: \"TIDE-53\"\nsplit_from: TIDE-2\n---\nSee TIDE-2."
        );
        // No frontmatter: not a ticket, unchanged.
        assert_eq!(rekey_ticket_text("See STORY-2.", &fx.j, &ka), "See STORY-2.");
        // Applying twice changes nothing.
        let once = rekey_ticket_text(text, &fx.j, &ka);
        assert_eq!(rekey_ticket_text(&once, &fx.j, &ka), once);
    }

    #[test]
    fn text_rewrites_only_id_shaped_words() {
        // Hand-typed ids such as `1` or `setup` are ordinary words in prose: only a
        // structured field takes them.
        let fx = fixture("words");
        let ka = fx.ka();
        let mut j = fx.j.clone();
        j.tickets.get_mut(&ka).unwrap().extend([("1".to_string(), "TIDE-80".to_string()), ("setup".to_string(), "TIDE-81".to_string())]);
        let text = story("TIDE-60", "depends_on: [setup, 1]\n", "Step 1 of the setup, after STORY-2.");
        assert_eq!(
            rekey_ticket_text(&text, &j, &ka),
            story("TIDE-60", "depends_on: [TIDE-81, TIDE-80]\n", "Step 1 of the setup, after TIDE-2.")
        );
        let mut v = serde_json::json!({"key": "setup", "n": "1", "depends_on": ["STORY-2"]});
        set_json_deep(&mut v, &|s| resolve(&j, &ka, s));
        assert_eq!(v, serde_json::json!({"key": "setup", "n": "1", "depends_on": ["TIDE-2"]}));
    }

    #[test]
    fn a_component_with_nothing_to_rename_still_follows_its_links() {
        // cli holds only keyed tickets, so the journal has no map for it; its link to app's STORY-2 still moves.
        let fx = fixture("nomap");
        let mut j = fx.j.clone();
        j.tickets.remove(&fx.kb());
        std::fs::remove_dir_all(crate::config::stories_path(&fx.b)).unwrap();
        put(&st(&fx.b, "TIDE-90.md"), &story("TIDE-90", "depends_on: [STORY-2]\n", "x"));
        apply(&fx.roots(), &j, &fx.db).unwrap();
        assert!(read(&st(&fx.b, "TIDE-90.md")).contains("depends_on: [TIDE-2]"));
    }

    #[test]
    fn an_unreadable_ticket_is_renamed_by_its_name() {
        let fx = fixture("bytes");
        std::fs::write(st(&fx.a, "login-fix.md"), b"---\nid: login-fix\ntitle: \xff\n---\n").unwrap();
        fx.apply().unwrap();
        assert!(!st(&fx.a, "login-fix.md").exists());
        assert_eq!(std::fs::read(st(&fx.a, "TIDE-51.md")).unwrap(), b"---\nid: login-fix\ntitle: \xff\n---\n");
    }

    #[test]
    fn a_failed_step_stops_and_names_its_file() {
        // The roadmap step fails: the error names the file, and the SQLite step after it has not run.
        let fx = fixture("fails");
        let rm = roadmap_store::project_dir(&fx.a).join("roadmap.json");
        let good = read(&rm);
        std::fs::write(&rm, "{ not json").unwrap();
        let e = fx.apply().unwrap_err();
        assert!(e.contains("roadmap.json"), "{e}");
        let s: String = fx.conn().query_row("SELECT story FROM telegram_alerts WHERE ref = 'r1'", [], |x| x.get(0)).unwrap();
        assert_eq!(s, "STORY-2", "nothing after the failed step ran");
        assert!(st(&fx.a, "TIDE-1.md").exists(), "the steps before it did");
        // Fixed, the same journal finishes it.
        std::fs::write(&rm, good).unwrap();
        fx.apply().unwrap();
        let s: String = fx.conn().query_row("SELECT story FROM telegram_alerts WHERE ref = 'r1'", [], |x| x.get(0)).unwrap();
        assert_eq!(s, "TIDE-2");
        assert_eq!(roadmap_store::load_roadmap(&roadmap_store::project_dir(&fx.a)).unwrap().features[0].id, "TIDE-53");
    }

    #[test]
    fn a_taken_name_is_not_overwritten() {
        // Two files of one component with one id: the second keeps its name, nothing is lost.
        let fx = fixture("taken");
        put(&st(&fx.a, "copy.md"), &story("STORY-3", "", "copy"));
        let mut j = fx.j.clone();
        j.tickets.get_mut(&fx.ka()).unwrap().insert("STORY-3".into(), "TIDE-70".into());
        put(&st(&fx.a, "STORY-3.md"), &story("STORY-3", "", "first"));
        apply(&fx.roots(), &j, &fx.db).unwrap();
        assert!(read(&st(&fx.a, "TIDE-70.md")).contains("first") || read(&st(&fx.a, "TIDE-70.md")).contains("copy"));
        let left = ["copy.md", "STORY-3.md"].iter().filter(|n| st(&fx.a, n).exists()).count();
        assert_eq!(left, 1, "one of the two keeps its old name");
    }

    // ---- the launch (Task 6) ---------------------------------------------

    use std::cell::RefCell;

    /// `launch` on the fixture's project, its counter calls recorded.
    fn launch_fx(fx: &Fx, counter: &RefCell<Vec<u32>>) -> Launch {
        launch("Tidepool", "TIDE", &fx.roots(), &fx.db, &|n| {
            counter.borrow_mut().push(n);
            Ok(())
        })
    }

    fn titles(root: &Path) -> Vec<String> {
        crate::timeline::list_notifications(root).into_iter().map(|n| n.title).collect()
    }

    fn git(root: &Path, args: &[&str]) -> String {
        crate::git::run_git(root, &args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
            .unwrap_or_else(|e| panic!("git {args:?}: {e}"))
    }

    /// A one-component project in a git repository with one commit: tickets
    /// `(id, status)` and the local branches `branches`.
    fn repo(tag: &str, tickets: &[(&str, &str)], branches: &[&str]) -> (PathBuf, Vec<PathBuf>) {
        let base = std::env::temp_dir().join(format!(
            "mezkaa-rekey-launch-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("tidepool");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["config", "user.email", "t@t.dev"]);
        git(&root, &["config", "user.name", "Test"]);
        put(&root.join("README.md"), "x\n");
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-q", "-m", "first"]);
        for b in branches {
            git(&root, &["branch", b]);
        }
        for (id, status) in tickets {
            put(&st(&root, &format!("{id}.md")), &format!("---\nid: {id}\ntitle: T {id}\nstatus: {status}\n---\n\nBody.\n"));
        }
        (base, vec![root])
    }

    /// A database for a project with no rows to rewrite.
    fn empty_db(data: &Path) -> TestDb {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::migrate(&conn).unwrap();
        TestDb { conn: Mutex::new(conn), data: data.to_path_buf() }
    }

    fn launch_repo(base: &Path, roots: &[PathBuf]) -> Launch {
        launch("Tidepool", "TIDE", roots, &empty_db(&base.join("data")), &|_| Ok(()))
    }

    #[test]
    fn launch_renames_then_clears_journal() {
        let fx = fixture("launch");
        let counter = RefCell::new(Vec::new());
        assert_eq!(launch_fx(&fx, &counter), Launch::Renamed);
        assert!(!fx.a.join(".mezkaa").join(JOURNAL).exists(), "the journal is removed");
        assert_eq!(pending(&fx.a), None);
        assert!(st(&fx.a, "TIDE-1.md").exists() && st(&fx.b, "TIDE-52.md").exists());
        assert!(!st(&fx.a, "STORY-1.md").exists());
        assert_eq!(*counter.borrow(), vec![fx.j.last_n], "the counter is set to the highest number used");
        assert_eq!(roadmap_store::load_roadmap(&roadmap_store::project_dir(&fx.a)).unwrap().features[0].id, "TIDE-53");
        let s: String = fx.conn().query_row("SELECT story FROM telegram_alerts WHERE ref = 'r1'", [], |x| x.get(0)).unwrap();
        assert_eq!(s, "TIDE-2");
        // Nothing is left to rename: the next launch leaves the project alone and tells nothing.
        let before = snapshot(&fx);
        assert_eq!(launch_fx(&fx, &counter), Launch::Nothing);
        assert_eq!(snapshot(&fx), before);
        assert_eq!(counter.borrow().len(), 1);
    }

    #[test]
    fn failed_step_keeps_journal_and_notice() {
        let fx = fixture("launch-fails");
        let rm = roadmap_store::project_dir(&fx.a).join("roadmap.json");
        let good = read(&rm);
        let counter = RefCell::new(Vec::new());
        // The map is built from the files before anything changes; then the roadmap breaks
        // mid-rename (here: before the launch reads it, through a journal written first).
        let j = Journal { key: "TIDE".into(), project: "Tidepool".into(), ..fx.j.clone() };
        write_journal(&fx.a, &j).unwrap();
        std::fs::write(&rm, "{ not json").unwrap();
        let Launch::Failed(reason) = launch_fx(&fx, &counter) else { panic!("not failed") };
        assert!(reason.contains("roadmap.json") && reason.contains(&roadmap_store::project_dir(&fx.a).display().to_string()), "{reason}");
        assert!(counter.borrow().is_empty(), "the counter is set only after every step");
        // The journal stays, with the error; the guard and the notice carry the reason.
        let kept = read_journal(&fx.a).unwrap().expect("the journal stays");
        assert_eq!(kept.error.as_deref(), Some(reason.as_str()));
        assert_eq!((kept.tickets.clone(), kept.features.clone()), (fx.j.tickets.clone(), fx.j.features.clone()));
        let text = format!("Ticket keys for Tidepool could not be switched: {reason}. Fix it and restart Mezkaa.");
        assert_eq!(pending(&fx.a), Some(text.clone()));
        assert_eq!(titles(&fx.a).iter().filter(|t| **t == text).count(), 1);
        // A second failed launch with the same reason adds no second unread notice.
        assert!(matches!(launch_fx(&fx, &counter), Launch::Failed(_)));
        assert_eq!(titles(&fx.a).iter().filter(|t| **t == text).count(), 1);
        // Fixed, the next launch finishes from the journal.
        std::fs::write(&rm, good).unwrap();
        assert_eq!(launch_fx(&fx, &counter), Launch::Renamed);
        assert_eq!(pending(&fx.a), None);
        assert_eq!(*counter.borrow(), vec![fx.j.last_n]);
        assert_eq!(roadmap_store::load_roadmap(&roadmap_store::project_dir(&fx.a)).unwrap().features[0].id, "TIDE-53");
    }

    #[test]
    fn an_unreadable_roadmap_before_the_journal_changes_nothing() {
        let fx = fixture("launch-unreadable");
        let rm = roadmap_store::project_dir(&fx.a).join("roadmap.json");
        std::fs::write(&rm, "{ not json").unwrap();
        let before = snapshot(&fx);
        let Launch::Failed(reason) = launch_fx(&fx, &RefCell::new(Vec::new())) else { panic!("not failed") };
        assert!(reason.contains("roadmap.json"), "{reason}");
        assert!(!fx.a.join(".mezkaa").join(JOURNAL).exists(), "no journal: nothing was changed");
        assert_eq!(pending(&fx.a), None, "nothing half done, so nothing is refused");
        let after = snapshot(&fx);
        assert_eq!(after.1, before.1);
        assert!(titles(&fx.a).iter().any(|t| t.starts_with("Ticket keys for Tidepool could not be switched: roadmap.json")));
    }

    #[test]
    fn a_failed_counter_keeps_the_journal() {
        let fx = fixture("launch-counter");
        let r = launch("Tidepool", "TIDE", &fx.roots(), &fx.db, &|_| Err("database is locked".into()));
        assert_eq!(r, Launch::Failed("database is locked".into()));
        assert_eq!(read_journal(&fx.a).unwrap().unwrap().error.as_deref(), Some("database is locked"));
        assert!(pending(&fx.a).unwrap().contains(": database is locked. Fix it"));
    }

    #[test]
    fn a_cut_off_launch_is_finished_from_its_journal() {
        // The journal is there and half the steps ran; a worktree made since does not hold it back.
        let fx = fixture("launch-cut");
        let mut j = fx.j.clone();
        j.project = "Tidepool".into();
        write_journal(&fx.a, &j).unwrap();
        apply_until(&fx.roots(), &j, &fx.db, 5).unwrap();
        std::fs::create_dir_all(fx.a.join(".mezkaa").join("wt").join("r1")).unwrap();
        assert!(pending(&fx.a).unwrap().contains(": the switch did not finish. Fix it"));
        let counter = RefCell::new(Vec::new());
        assert_eq!(launch_fx(&fx, &counter), Launch::Renamed);
        assert_eq!(pending(&fx.a), None);
        let twin = fixture("launch-cut-twin");
        twin.apply().unwrap();
        let strip = |fx: &Fx| {
            let (files, rows) = snapshot(fx);
            let files: BTreeMap<String, Vec<u8>> = files
                .into_iter()
                .filter(|(p, _)| !p.contains("/wt/"))
                .map(|(p, b)| {
                    let base = fx.base.to_string_lossy().into_owned();
                    (p.replace(&base, ""), String::from_utf8_lossy(&b).replace(&base, "").into_bytes())
                })
                .collect();
            let rows: Vec<String> = rows.into_iter().map(|r| r.replace(&fx.base.to_string_lossy().into_owned(), "")).collect();
            (files, rows)
        };
        assert_eq!(strip(&fx), strip(&twin), "the same end state as an uncut rename");
    }

    #[test]
    fn waits_with_a_worktree() {
        let fx = fixture("launch-wt");
        std::fs::create_dir_all(fx.b.join(".mezkaa").join("wt").join("story-STORY-3")).unwrap();
        let before = snapshot(&fx);
        let counter = RefCell::new(Vec::new());
        assert_eq!(launch_fx(&fx, &counter), Launch::Waits);
        let text = "Ticket keys: Tidepool will switch to TIDE-n at the next launch after its running tickets finish.";
        assert_eq!(titles(&fx.a).iter().filter(|t| *t == text).count(), 1);
        assert!(!fx.a.join(".mezkaa").join(JOURNAL).exists(), "no journal while it waits");
        assert_eq!(pending(&fx.a), None, "waiting refuses nothing");
        assert!(counter.borrow().is_empty());
        let (files, rows) = snapshot(&fx);
        assert_eq!(rows, before.1);
        let changed: Vec<&String> = files.keys().filter(|k| before.0.get(*k) != files.get(*k)).collect();
        assert_eq!(changed, [&fx.a.join(".mezkaa").join("notifications.jsonl").to_string_lossy().into_owned()], "only the notice");
        // The next launch waits again and tells once.
        assert_eq!(launch_fx(&fx, &counter), Launch::Waits);
        assert_eq!(titles(&fx.a).iter().filter(|t| *t == text).count(), 1);
        // The worktree gone, it renames.
        std::fs::remove_dir_all(fx.b.join(".mezkaa").join("wt")).unwrap();
        assert_eq!(launch_fx(&fx, &counter), Launch::Renamed);
    }

    #[test]
    fn split_parent_with_phase_branches_does_not_wait() {
        let (base, roots) = repo(
            "split-parent",
            &[("STORY-5", "split"), ("STORY-5-P1", "done"), ("STORY-5-P2", "done")],
            &["agent/STORY-5-P1", "agent/STORY-5-P2"],
        );
        assert_eq!(work_in_flight(&roots), Ok(false));
        // An unfinished phase still waits.
        put(&st(&roots[0], "STORY-5-P2.md"), "---\nid: STORY-5-P2\ntitle: T\nstatus: in_progress\n---\n\nBody.\n");
        assert_eq!(work_in_flight(&roots), Ok(true));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn waits_with_an_unfinished_branch() {
        for (status, branch) in [("in_progress", "agent/STORY-2"), ("needs_human", "agent/story-2-1"), ("review", "agent/STORY-2")] {
            let (base, roots) = repo("branch", &[("STORY-1", "ready"), ("STORY-2", status)], &[branch]);
            assert_eq!(launch_repo(&base, &roots), Launch::Waits, "{status} {branch}");
            assert!(st(&roots[0], "STORY-2.md").exists(), "nothing renamed");
            assert!(!roots[0].join(".mezkaa").join(JOURNAL).exists());
            assert_eq!(git(&roots[0], &["branch", "--list", branch]).trim_start_matches(['*', ' ']), branch);
            let _ = std::fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn leftover_branch_of_a_done_ticket_does_not_wait() {
        // STORY-2 is done and left its branch; STORY-1 is unfinished, but `agent/STORY-12` is not its.
        let (base, roots) = repo(
            "leftover",
            &[("STORY-1", "in_progress"), ("STORY-2", "done"), ("STORY-12", "merged")],
            &["agent/STORY-2", "agent/STORY-12", "feature/sorting"],
        );
        assert_eq!(launch_repo(&base, &roots), Launch::Renamed);
        let root = &roots[0];
        assert!(st(root, "TIDE-1.md").exists() && st(root, "TIDE-2.md").exists() && st(root, "TIDE-12.md").exists());
        let branches = git(root, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
        assert!(branches.lines().any(|b| b == "agent/STORY-2"), "a branch is never renamed: {branches}");
        // The journal was kept out of git while it existed.
        let exclude = read(&root.join(".git").join("info").join("exclude"));
        assert!(exclude.lines().any(|l| l == ".mezkaa/rekey.json"), "{exclude}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_keyed_project_is_left_alone() {
        let (base, roots) = repo("keyed", &[("TIDE-1", "in_progress"), ("TIDE-2", "ready")], &["agent/TIDE-1"]);
        assert_eq!(launch_repo(&base, &roots), Launch::Nothing, "already keyed: no wait, no notice");
        assert!(titles(&roots[0]).is_empty());
        let (base2, roots2) = repo("empty", &[], &[]);
        assert_eq!(launch_repo(&base2, &roots2), Launch::Nothing);
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&base2);
    }

    /// Looks for the journal when the last step (SQLite) runs.
    struct Watch<'a>(&'a TestDb, &'a Path, RefCell<Vec<bool>>);

    impl RekeyDb for Watch<'_> {
        fn rekey(&self, roots: &[PathBuf], j: &Journal) -> Result<(), String> {
            self.2.borrow_mut().push(self.1.join(".mezkaa").join(JOURNAL).exists());
            self.0.rekey(roots, j)
        }
    }

    #[test]
    fn the_journal_stands_until_every_step_is_done() {
        let fx = fixture("launch-order");
        let watch = Watch(&fx.db, &fx.a, RefCell::new(Vec::new()));
        let at_counter = RefCell::new(Vec::new());
        let r = launch("Tidepool", "TIDE", &fx.roots(), &watch, &|_| {
            at_counter.borrow_mut().push(fx.a.join(".mezkaa").join(JOURNAL).exists());
            Ok(())
        });
        assert_eq!(r, Launch::Renamed);
        assert_eq!(*watch.2.borrow(), vec![true], "written before the first change, there at the last step");
        assert_eq!(*at_counter.borrow(), vec![true], "and while the counter is set");
        assert!(!fx.a.join(".mezkaa").join(JOURNAL).exists());
    }

    #[test]
    fn branch_names_reads_whole_ids() {
        assert!(branch_names("agent/STORY-1", "STORY-1"));
        assert!(branch_names("agent/story-1-2", "STORY-1"));
        assert!(branch_names("agent/STORY-1-P1", "STORY-1"));
        assert!(branch_names("agent/login-fix", "login fix"), "its branch form");
        assert!(!branch_names("agent/STORY-12", "STORY-1"));
        assert!(!branch_names("agent/XSTORY-1", "STORY-1"));
        assert!(!branch_names("feature/sorting", "STORY-1"));
        assert!(!branch_names("agent/é", "STORY-1"));
    }

    #[test]
    fn pending_refuses_with_the_verbatim_text() {
        let fx = fixture("pending");
        assert_eq!(pending(&fx.a), None);
        // A root that is no folder, or is gone, holds no journal.
        put(&fx.base.join("a-file"), "x");
        assert_eq!(pending(&fx.base.join("a-file")), None);
        assert_eq!(pending(&fx.base.join("gone")), None);
        let mut j = fx.j.clone();
        j.project = "Tidepool".into();
        j.error = Some("roadmap.json could not be read: expected value.".into());
        write_journal(&fx.a, &j).unwrap();
        assert_eq!(
            pending(&fx.a).as_deref(),
            Some("Ticket keys for Tidepool could not be switched: roadmap.json could not be read: expected value. Fix it and restart Mezkaa.")
        );
        // A journal that does not read refuses too, naming its file.
        std::fs::write(fx.a.join(".mezkaa").join(JOURNAL), "{").unwrap();
        let t = pending(&fx.a).unwrap();
        assert!(t.starts_with("Ticket keys for app could not be switched: rekey journal is unreadable"), "{t}");
        assert!(t.contains(&fx.a.join(".mezkaa").join(JOURNAL).display().to_string()) && t.ends_with(". Fix it and restart Mezkaa."), "{t}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(c: &str, id: &str) -> (String, String) {
        (c.to_string(), id.to_string())
    }

    fn m(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    /// One component's map, flattened, for the single-component tests.
    fn one(tickets: &[(&str, &str)], features: &[&str]) -> (BTreeMap<String, String>, BTreeMap<String, String>, u32) {
        let ts: Vec<_> = tickets.iter().map(|(c, i)| t(c, i)).collect();
        let fs: Vec<String> = features.iter().map(|s| s.to_string()).collect();
        let (tm, fm, last) = build_map("TIDE", &ts, &fs);
        let mut all = BTreeMap::new();
        for (_, mm) in tm {
            all.extend(mm);
        }
        (all, fm, last)
    }

    fn jr(tickets: &[(&str, &[(&str, &str)])], features: &[(&str, &str)]) -> Journal {
        Journal {
            key: "TIDE".into(),
            project: "Tidepool".into(),
            tickets: tickets.iter().map(|(c, p)| (c.to_string(), m(p))).collect(),
            features: m(features),
            last_n: 0,
            error: None,
        }
    }

    #[test]
    fn map_story_n() {
        let (map, _, last) = one(&[("a", "STORY-1"), ("a", "STORY-5")], &[]);
        assert_eq!(map, m(&[("STORY-1", "TIDE-1"), ("STORY-5", "TIDE-5")]));
        assert_eq!(last, 5);
    }

    #[test]
    fn map_split_follows_parent() {
        let (map, _, _) = one(&[("a", "STORY-2"), ("a", "STORY-2-P1"), ("a", "STORY-2-P2")], &[]);
        assert_eq!(map["STORY-2-P1"], "TIDE-2-P1");
        assert_eq!(map["STORY-2-P2"], "TIDE-2-P2");
        assert_eq!(map["STORY-2"], "TIDE-2");
    }

    #[test]
    fn map_padding_dropped() {
        let (map, _, _) = one(&[("a", "STORY-007"), ("a", "STORY-007-P1")], &[]);
        assert_eq!(map, m(&[("STORY-007", "TIDE-7"), ("STORY-007-P1", "TIDE-7-P1")]));
    }

    #[test]
    fn map_clash_between_components() {
        let (map, _, last) = one(&[("b", "STORY-001"), ("a", "STORY-1"), ("b", "STORY-001-P1"), ("b", "STORY-2")], &[]);
        assert_eq!(map["STORY-001"], "TIDE-1");
        assert_eq!(map["STORY-001-P1"], "TIDE-1-P1");
        assert_eq!(map["STORY-1"], "TIDE-3");
        assert_eq!(map["STORY-2"], "TIDE-2");
        assert_eq!(last, 3);
    }

    #[test]
    fn map_same_id_in_two_components() {
        let ts = vec![t("a", "STORY-1"), t("b", "STORY-1"), t("b", "STORY-1-P1")];
        let (tm, _, last) = build_map("TIDE", &ts, &[]);
        assert_eq!(tm["a"], m(&[("STORY-1", "TIDE-1")]));
        assert_eq!(tm["b"], m(&[("STORY-1", "TIDE-2"), ("STORY-1-P1", "TIDE-2-P1")]));
        assert_eq!(last, 2);
    }

    #[test]
    fn map_clash_padded() {
        let (map, _, last) = one(&[("a", "STORY-007"), ("a", "STORY-7")], &[]);
        assert_eq!(map["STORY-007"], "TIDE-7");
        assert_eq!(map["STORY-7"], "TIDE-8");
        assert_eq!(last, 8);
    }

    #[test]
    fn map_clash_with_existing_keyed() {
        let (map, _, last) = one(&[("a", "TIDE-3"), ("a", "STORY-3")], &["TIDE-4"]);
        assert_eq!(map, m(&[("STORY-3", "TIDE-5")]));
        assert_eq!(last, 5);
    }

    #[test]
    fn map_hand_typed_gets_next() {
        let (map, _, last) = one(&[("a", "STORY-1"), ("a", "login-fix"), ("a", "STORY-4")], &[]);
        assert_eq!(map["login-fix"], "TIDE-5");
        assert_eq!(map["STORY-4"], "TIDE-4");
        assert_eq!(last, 5);
    }

    #[test]
    fn map_features_after_tickets() {
        let (_, fm, last) = one(&[("a", "STORY-1"), ("a", "STORY-3")], &["f-2", "f-1"]);
        assert_eq!(fm, m(&[("f-1", "TIDE-4"), ("f-2", "TIDE-5")]));
        assert_eq!(last, 5);
    }

    #[test]
    fn map_already_keyed_omitted() {
        let (map, fm, last) = one(&[("a", "TIDE-2"), ("a", "TIDE-2-P1"), ("a", "STORY-1")], &["TIDE-9"]);
        assert_eq!(map, m(&[("STORY-1", "TIDE-1")]));
        assert!(fm.is_empty());
        assert_eq!(last, 9);
    }

    #[test]
    fn resolve_own_component_first() {
        let j = jr(&[("a", &[("STORY-1", "TIDE-1")]), ("b", &[("STORY-1", "TIDE-2")])], &[]);
        assert_eq!(resolve(&j, "b", "STORY-1").as_deref(), Some("TIDE-2"));
        assert_eq!(resolve(&j, "a", "STORY-1").as_deref(), Some("TIDE-1"));
    }

    #[test]
    fn resolve_unique_elsewhere() {
        let j = jr(&[("a", &[("STORY-1", "TIDE-1")]), ("b", &[("STORY-2", "TIDE-2")])], &[("f-1", "TIDE-3")]);
        assert_eq!(resolve(&j, "b", "STORY-1").as_deref(), Some("TIDE-1"));
        assert_eq!(resolve(&j, "b", "f-1").as_deref(), Some("TIDE-3"));
        assert_eq!(resolve(&j, "b", "STORY-9"), None);
    }

    #[test]
    fn resolve_ambiguous_elsewhere_is_none() {
        let j = jr(&[("a", &[("STORY-1", "TIDE-1")]), ("b", &[("STORY-1", "TIDE-2")]), ("c", &[])], &[]);
        assert_eq!(resolve(&j, "c", "STORY-1"), None);
    }

    #[test]
    fn rewrite_whole_words_only() {
        let j = jr(&[("a", &[("STORY-3", "TIDE-3"), ("STORY-3-P1", "TIDE-3-P1")])], &[]);
        assert_eq!(rewrite_ids("after STORY-3.", &j, "a"), "after TIDE-3.");
        assert_eq!(
            rewrite_ids("STORY-30 XSTORY-3 STORY-3_x a-STORY-3", &j, "a"),
            "STORY-30 XSTORY-3 STORY-3_x a-STORY-3"
        );
        assert_eq!(rewrite_ids("(STORY-3-P1), STORY-3", &j, "a"), "(TIDE-3-P1), TIDE-3");
        assert_eq!(rewrite_ids("é STORY-3", &j, "a"), "é TIDE-3");
    }

    #[test]
    fn rewrite_case_insensitive() {
        let j = jr(&[("a", &[("STORY-3", "TIDE-3")])], &[]);
        assert_eq!(rewrite_ids("see story-3 and Story-3.", &j, "a"), "see TIDE-3 and TIDE-3.");
    }

    #[test]
    fn journal_round_trip() {
        let root = std::env::temp_dir().join(format!("mezkaa-rekey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(read_journal(&root).unwrap(), None);
        let mut j = jr(&[("a", &[("STORY-1", "TIDE-1")])], &[("f-1", "TIDE-2")]);
        j.last_n = 2;
        j.error = Some("x".into());
        write_journal(&root, &j).unwrap();
        assert_eq!(read_journal(&root).unwrap(), Some(j));
        assert!(!root.join(".mezkaa").join("rekey.json.tmp").exists());
        clear_journal(&root).unwrap();
        clear_journal(&root).unwrap();
        assert_eq!(read_journal(&root).unwrap(), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
