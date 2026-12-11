//! Roadmap approval: the one code path that puts a roadmap feature's ticket drafts on the
//! Board, as new story files in a component's `.mezkaa/stories/`. It is the only writer into a
//! repository of the roadmap: refusals (every draft's file text read back among them) come
//! before any number is taken or file written, a file is created and never
//! overwritten (`create_ticket`, taking the next number while a name is taken), each written
//! ticket is recorded on the feature and saved at once, and an approval cut off half-way is
//! finished by the next one: a ticket whose record was lost is found again on the Board by
//! `roadmap_feature` and title, recorded and saved at once (even when the approval is then
//! refused), and is not written twice. What exists on disk and which slugs
//! are taken come in as closures; the ids come from the project's counter the caller passes.

use crate::chat_actions::stories_dir_inside;
use crate::features::feature_slug;
use crate::orchestrator::resolve_component_root;
use crate::roadmap::norm;
use crate::roadmap_features::{path_in_comps, Comp, Decision, Feature, Placed, Roadmap, Ticket, GONE_FEATURE};
use crate::roadmap_run::folder_gone;
use crate::roadmap_tickets::{approval_order, check_tickets, ticket_file_text, FileFields, TicketDraft, TicketKnown};
use crate::stories::ParsedStory;
use serde::Serialize;
use std::path::Path;

/// How many taken file names a create steps over before it gives up (the chat's writer's).
const CREATE_TRIES: usize = 1000;

/// What approval looks at: the project's components and the Board as it is now.
pub struct Board<'a> {
    pub comps: &'a [Comp],
    /// The group's component paths, as `db::group_component_paths` gives them.
    pub paths: &'a [String],
    pub stories: &'a [ParsedStory],
    pub exists: &'a dyn Fn(&Path) -> bool,
    pub slug_taken: &'a dyn Fn(&Path, &str) -> bool,
}

/// What an approval did. `written` and `found` are ticket ids; `failed` is why it stopped.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Approved {
    pub feature: String,
    pub written: Vec<String>,
    pub found: Vec<String>,
    pub failed: Option<String>,
}

fn comp_named<'a>(b: &'a Board, name: &str) -> Option<&'a Comp> {
    b.comps.iter().find(|c| c.name == name)
}

/// The Board's tickets as the checks read them: every story but this feature's own.
fn board_tickets(b: &Board, feature: &str) -> Vec<Ticket> {
    b.stories
        .iter()
        .filter(|s| s.frontmatter.roadmap_feature.as_deref() != Some(feature))
        .map(|s| Ticket {
            id: s.frontmatter.id.clone(),
            title: s.frontmatter.title.clone(),
            state: s.frontmatter.status.clone().unwrap_or_default(),
            feature: s.frontmatter.feature.clone().unwrap_or_default(),
            component: String::new(),
        })
        .collect()
}

fn shown(d: &TicketDraft) -> String {
    if d.title.is_empty() {
        d.key.clone()
    } else {
        d.title.clone()
    }
}

/// The Board holds a story with `id`; for this feature's own placed ticket (`own`), one that
/// carries this feature's `roadmap_feature` too.
fn dep_on_board(b: &Board, id: &str, own: Option<&str>) -> bool {
    b.stories.iter().any(|s| {
        s.frontmatter.id == id && own.is_none_or(|f| s.frontmatter.roadmap_feature.as_deref() == Some(f))
    })
}

fn gone_dependency(id: &str, title: &str) -> String {
    format!("{id} is no longer on the Board. Edit the ticket \"{title}\" that depends on it.")
}

fn name_taken(title: &str, component: &str) -> String {
    format!("A feature named \"{title}\" already exists in {component}. Rename this one first.")
}

/// The component of a Board story in another feature of this feature's name (its slug): one
/// with no branch yet, which `slug_taken` cannot see. A story of this roadmap feature does not
/// count. The component is the one whose folder holds the story's file, else the first draft's.
fn board_feature_named(f: &Feature, b: &Board, unplaced: &[&TicketDraft]) -> Option<String> {
    let slug = feature_slug(&f.title);
    let s = b.stories.iter().find(|s| {
        s.frontmatter.roadmap_feature.as_deref() != Some(f.id.as_str())
            && s.frontmatter.feature.as_deref().is_some_and(|t| feature_slug(t) == slug)
    })?;
    let home = b.comps.iter().find(|c| Path::new(&s.file).starts_with(&c.root)).map(|c| c.name.clone());
    Some(home.or_else(|| unplaced.first().map(|d| d.component.clone())).unwrap_or_default())
}

/// Every refusal that comes before a write (spec §8.4), on the roadmap as it stands once the
/// tickets already on the Board are recorded.
fn refuse(r: &Roadmap, f: &Feature, b: &Board) -> Result<(), String> {
    let unplaced: Vec<&TicketDraft> = f.tickets.iter().filter(|d| !f.placed.iter().any(|p| p.key == d.key)).collect();
    if f.placed.is_empty() {
        if let Some(name) = board_feature_named(f, b, &unplaced) {
            return Err(name_taken(&f.title, &name));
        }
    }
    let mut seen: Vec<&str> = Vec::new();
    for d in &unplaced {
        if seen.contains(&d.component.as_str()) {
            continue;
        }
        seen.push(&d.component);
        let Some(c) = comp_named(b, &d.component) else { continue };
        if f.placed.is_empty() && (b.slug_taken)(&c.root, &feature_slug(&f.title)) {
            return Err(name_taken(&f.title, &c.name));
        }
        if !(b.exists)(&c.root) {
            return Err(folder_gone(c));
        }
    }
    for d in &unplaced {
        for dep in &d.depends_on {
            let (id, own) = match f.tickets.iter().find(|t| t.key == *dep) {
                // This feature's own ticket: only one already placed is a Board id.
                Some(t) => match f.placed.iter().find(|p| p.key == t.key) {
                    Some(p) => (p.id.as_str(), true),
                    None => continue,
                },
                None => (dep.as_str(), false),
            };
            if !dep_on_board(b, id, own.then_some(f.id.as_str())) {
                return Err(gone_dependency(id, &d.title));
            }
        }
    }
    let mine: Vec<Comp> = b.comps.iter().filter(|c| f.components.contains(&c.name)).cloned().collect();
    let comps: &[Comp] = if mine.is_empty() { b.comps } else { &mine };
    let tickets = board_tickets(b, &f.id);
    let other_titles: Vec<String> =
        r.features.iter().filter(|o| o.id != f.id).flat_map(|o| o.tickets.iter().map(|t| t.title.clone())).collect();
    let k = TicketKnown { components: comps, tickets: &tickets, other_titles: &other_titles, exists: b.exists };
    for fail in check_tickets(&f.tickets, &k, false) {
        let mine = fail.key.is_empty() || unplaced.iter().any(|d| d.key == fail.key);
        if mine {
            let title = unplaced.iter().find(|d| d.key == fail.key).map(|d| shown(d)).unwrap_or_default();
            return Err(format!("\"{title}\": {}", fail.check));
        }
    }
    // Every unplaced draft's file text, read back, before any number is taken (`write_one`
    // checks again). Its id and its own unplaced dependencies' ids are not known yet:
    // `PROBE_ID` stands for each.
    for d in &unplaced {
        let Some(c) = comp_named(b, &d.component) else { continue };
        let deps: Vec<String> = d
            .depends_on
            .iter()
            .map(|dep| match f.tickets.iter().find(|t| t.key == *dep) {
                Some(t) => f.placed.iter().find(|p| p.key == t.key).map_or_else(|| PROBE_ID.to_string(), |p| p.id.clone()),
                None => dep.clone(),
            })
            .collect();
        file_text(f, d, c, b, PROBE_ID, &deps)?;
    }
    Ok(())
}

/// The id `refuse` reads a draft's file back under, before its number is known.
const PROBE_ID: &str = "STORY-1";

/// The file text of draft `d` of `f` in component `comp` as ticket `id` with `deps` as its
/// `depends_on`, read back by `ticket_file_text`: a reference deleted since the draft was read
/// is dropped (by the rule the read used), and the component is named as it resolves.
fn file_text(f: &Feature, d: &TicketDraft, comp: &Comp, b: &Board, id: &str, deps: &[String]) -> Result<String, String> {
    let mut d = d.clone();
    let names = [d.component.clone()];
    let mut refs: Vec<String> = Vec::new();
    for raw in &d.references {
        if let Some((_, p)) = path_in_comps(b.comps, b.exists, &names, raw) {
            if !refs.contains(&p) {
                refs.push(p);
            }
        }
    }
    d.references = refs;
    let resolved = resolve_component_root(&d.component, b.paths);
    let root_text = comp.root.to_string_lossy().into_owned();
    let comp_field = if resolved == root_text { d.component.clone() } else { root_text };
    let fields = FileFields {
        id,
        component: &comp_field,
        priority: f.priority,
        depends_on: deps,
        feature_title: &f.title,
        feature_id: &f.id,
    };
    ticket_file_text(&d, &fields)
}

/// Puts the feature's unplaced drafts on the Board. `next_id()` is the project's counter (one
/// `<KEY>-<n>` per call); `save` stores the roadmap after each file. Err: refused, nothing written.
/// Ok with `failed`: stopped there; what was written stays placed and the next approval
/// writes the rest.
pub fn approve(
    r: &mut Roadmap,
    feature: &str,
    b: &Board,
    next_id: &mut dyn FnMut() -> Result<String, String>,
    save: &mut dyn FnMut(&Roadmap) -> Result<(), String>,
) -> Result<Approved, String> {
    let f0 = r.features.iter().find(|f| f.id == feature).ok_or_else(|| GONE_FEATURE.to_string())?;
    if f0.decision != Decision::Kept {
        return Err("Keep the feature first.".to_string());
    }
    if f0.tickets.is_empty() {
        return Err("This feature has no tickets to approve.".to_string());
    }
    // Found again: a draft whose ticket is on the Board under this feature already.
    let mut w = r.clone();
    let mut found: Vec<String> = Vec::new();
    if let Some(f) = w.features.iter_mut().find(|f| f.id == feature) {
        for d in f.tickets.clone() {
            if f.placed.iter().any(|p| p.key == d.key) {
                continue;
            }
            let hit = b.stories.iter().find(|s| {
                s.frontmatter.roadmap_feature.as_deref() == Some(feature)
                    && norm(&s.frontmatter.title) == norm(&d.title)
                    && !f.placed.iter().any(|p| p.id == s.frontmatter.id)
            });
            if let Some(s) = hit {
                found.push(s.frontmatter.id.clone());
                f.placed.push(Placed {
                    key: d.key.clone(),
                    id: s.frontmatter.id.clone(),
                    component: d.component.clone(),
                    title: d.title.clone(),
                });
            }
        }
    }
    let mut out = Approved { feature: feature.to_string(), written: Vec::new(), found, failed: None };
    // Stored at once, before any refusal: a refused approval followed by a title edit or a
    // Write again then cannot write the found ticket a second time.
    if !out.found.is_empty() {
        let saved = save(&w);
        *r = w.clone();
        if let Err(e) = saved {
            out.failed = Some(e);
            return Ok(out);
        }
    }
    let f = w.features.iter().find(|f| f.id == feature).ok_or_else(|| GONE_FEATURE.to_string())?;
    refuse(&w, f, b)?;
    let order = {
        let f = w.features.iter().find(|f| f.id == feature).ok_or_else(|| GONE_FEATURE.to_string())?;
        approval_order(&f.tickets)
    };
    for i in order {
        match write_one(&mut w, feature, i, b, next_id) {
            Ok(None) => {}
            Ok(Some(id)) => {
                out.written.push(id);
                let saved = save(&w);
                *r = w.clone();
                if let Err(e) = saved {
                    out.failed = Some(e);
                    return Ok(out);
                }
            }
            Err(e) => {
                out.failed = Some(e);
                return Ok(out);
            }
        }
    }
    Ok(out)
}

/// Writes draft `i` of the feature, when it is not placed yet, and records it in `w`. The id
/// written; `None` for a draft already placed.
fn write_one(
    w: &mut Roadmap,
    feature: &str,
    i: usize,
    b: &Board,
    next_id: &mut dyn FnMut() -> Result<String, String>,
) -> Result<Option<String>, String> {
    let f = w.features.iter().find(|f| f.id == feature).ok_or_else(|| GONE_FEATURE.to_string())?;
    let d = f.tickets.get(i).ok_or_else(|| GONE_FEATURE.to_string())?.clone();
    if f.placed.iter().any(|p| p.key == d.key) {
        return Ok(None);
    }
    let comp = comp_named(b, &d.component).ok_or_else(|| format!("\"{}\" is not a component of this project.", d.component))?;
    let root: &Path = &comp.root;
    let dir = stories_dir_inside(root)?;
    let mut deps: Vec<String> = Vec::new();
    for dep in &d.depends_on {
        match f.tickets.iter().find(|t| t.key == *dep) {
            Some(t) => match f.placed.iter().find(|p| p.key == t.key) {
                // Placed before this approval: `refuse` looked at the Board. Placed in it: fresh.
                Some(p) => deps.push(p.id.clone()),
                None => return Err(format!("The ticket \"{}\" depends on \"{}\", which is not on the Board yet.", shown(&d), t.title)),
            },
            None => deps.push(dep.clone()),
        }
    }
    let mut id = next_id()?;
    for _ in 0..CREATE_TRIES {
        // The second guard: `refuse` read every draft back already.
        let text = file_text(f, &d, comp, b, &id, &deps)?;
        match crate::feedback_run::create_ticket(&dir, &id, &text) {
            Ok(_) => {
                let placed = Placed { key: d.key.clone(), id: id.clone(), component: d.component.clone(), title: d.title.clone() };
                if let Some(f) = w.features.iter_mut().find(|f| f.id == feature) {
                    f.placed.push(placed);
                }
                return Ok(Some(id));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => id = next_id()?,
            Err(e) => return Err(format!("Cannot write the ticket: {e}")),
        }
    }
    Err("No free ticket number was found.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roadmap_features::{Evidence, Horizon, Kind, Priority};
    use crate::roadmap::{Level, Size};
    use serde_json::json;
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    struct Fx {
        base: PathBuf,
        comps: Vec<Comp>,
        paths: Vec<String>,
        stories: Vec<ParsedStory>,
    }

    impl Fx {
        fn new(tag: &str) -> Fx {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let base = std::env::temp_dir().join(format!("mezkaa-approve-{tag}-{}-{nanos}", std::process::id()));
            let mut comps = Vec::new();
            for n in ["app", "cli"] {
                let root = base.join(n);
                std::fs::create_dir_all(&root).unwrap();
                comps.push(Comp { name: n.into(), root });
            }
            let paths = comps.iter().map(|c| c.root.to_string_lossy().into_owned()).collect();
            let mut fx = Fx { base, comps, paths, stories: Vec::new() };
            fx.stories = fx.base_stories();
            fx
        }
        fn base_stories(&self) -> Vec<ParsedStory> {
            vec![self.story("TIDE-3", "Sort by size", "app", None), self.story("TIDE-9", "Nine", "app", None)]
        }
        fn story(&self, id: &str, title: &str, comp: &str, rf: Option<&str>) -> ParsedStory {
            let root = self.comps.iter().find(|c| c.name == comp).unwrap().root.to_string_lossy().into_owned();
            ParsedStory {
                frontmatter: crate::stories::Frontmatter {
                    id: id.into(),
                    title: title.into(),
                    component: vec![root.clone()],
                    roadmap_feature: rf.map(str::to_string),
                    ..Default::default()
                },
                body: String::new(),
                file: format!("{root}/.mezkaa/stories/{id}.md"),
                error: None,
            }
        }
        fn files(&self, comp: &str) -> Vec<String> {
            let dir = self.base.join(comp).join(".mezkaa").join("stories");
            let mut v: Vec<String> = std::fs::read_dir(dir)
                .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default();
            v.sort();
            v
        }
        fn read(&self, comp: &str, id: &str) -> crate::stories::ParsedStory {
            crate::stories::parse_story_file(&self.base.join(comp).join(".mezkaa/stories").join(format!("{id}.md"))).unwrap()
        }
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn draft(key: &str, title: &str, comp: &str, deps: &[&str]) -> TicketDraft {
        serde_json::from_value(json!({
            "key": key, "title": title, "type": "chore", "component": comp, "estimate": "S",
            "depends_on": deps, "user_story": "As a user, I want it.", "context": "Because.",
            "requirements": ["Do it"], "acceptance": ["Given a, when b, then c"], "references": []
        }))
        .unwrap()
    }

    fn feature(id: &str, title: &str, decision: Decision, drafts: Vec<TicketDraft>) -> Feature {
        Feature {
            id: id.into(),
            title: title.into(),
            kind: Kind::Feature,
            what: "w".into(),
            why: "y".into(),
            evidence: vec![Evidence::User],
            builds_on: Vec::new(),
            priority: Priority::Must,
            size: Size::M,
            impact: Level::Medium,
            horizon: Horizon::Now,
            components: vec!["app".into()],
            depends_on: Vec::new(),
            related_tickets: Vec::new(),
            decision,
            yours: Vec::new(),
            by_user: false,
            fresh: false,
            objections: Vec::new(),
            exists_warning: false,
            tickets: drafts,
            tickets_left_out: Vec::new(),
            tickets_note: String::new(),
            tickets_failed: String::new(),
            tickets_unchallenged: false,
            placed: Vec::new(),
        }
    }

    fn roadmap(features: Vec<Feature>) -> Roadmap {
        Roadmap {
            understanding: None,
            features,
            left_out: Vec::new(),
            unused: Vec::new(),
            unused_points: Vec::new(),
            notes: Vec::new(),
            direction: String::new(),
            next_n: 1,
            generated_ms: 0,
        }
    }

    fn three() -> Vec<TicketDraft> {
        vec![draft("b", "Step B", "app", &["a"]), draft("a", "Step A", "app", &["TIDE-3"]), draft("c", "Step C", "app", &[])]
    }

    /// `fail_at`: the call (1-based) of `next_id` that fails; `save_fail_at`: the same for `save`.
    struct Run<'a> {
        fx: &'a Fx,
        counter: Cell<u32>,
        calls: Cell<u32>,
        fail_at: Cell<u32>,
        saves: RefCell<Vec<Roadmap>>,
        save_fail_at: Cell<usize>,
        taken: Cell<bool>,
        gone: RefCell<Vec<PathBuf>>,
    }

    impl<'a> Run<'a> {
        fn new(fx: &'a Fx) -> Run<'a> {
            Run {
                fx,
                counter: Cell::new(0),
                calls: Cell::new(0),
                fail_at: Cell::new(0),
                saves: RefCell::new(Vec::new()),
                save_fail_at: Cell::new(0),
                taken: Cell::new(false),
                gone: RefCell::new(Vec::new()),
            }
        }
        fn approve_with(&self, r: &mut Roadmap, stories: &[ParsedStory], comps: &[Comp], paths: &[String]) -> Result<Approved, String> {
            let exists = |p: &Path| !self.gone.borrow().iter().any(|g| g == p);
            let taken = |_: &Path, _: &str| self.taken.get();
            let b = Board { comps, paths, stories, exists: &exists, slug_taken: &taken };
            // The counter as `reserve_ids` keeps it: past the Board's highest and every id handed out.
            let hi = stories.iter().filter_map(|s| crate::keys::number_of(&s.frontmatter.id, "TIDE")).max().unwrap_or(0);
            let mut next = || -> Result<String, String> {
                self.calls.set(self.calls.get() + 1);
                if self.calls.get() == self.fail_at.get() {
                    return Err("number store broke".into());
                }
                let n = hi.max(self.counter.get()) + 1;
                self.counter.set(n);
                Ok(crate::keys::format_id("TIDE", n))
            };
            let mut save = |r: &Roadmap| -> Result<(), String> {
                let n = self.saves.borrow().len() + 1;
                if n == self.save_fail_at.get() {
                    return Err("disk full".into());
                }
                self.saves.borrow_mut().push(r.clone());
                Ok(())
            };
            approve(r, "f-1", &b, &mut next, &mut save)
        }
        fn approve(&self, r: &mut Roadmap) -> Result<Approved, String> {
            self.approve_with(r, &self.fx.stories, &self.fx.comps, &self.fx.paths)
        }
    }

    #[test]
    fn approve_writes_ready_tickets_numbered_after_the_highest_in_dependency_order() {
        let fx = Fx::new("order");
        let run = Run::new(&fx);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, three())]);
        let out = run.approve(&mut r).unwrap();
        assert_eq!(out.feature, "f-1");
        assert_eq!(out.written, vec!["TIDE-10", "TIDE-11", "TIDE-12"]);
        assert!(out.found.is_empty() && out.failed.is_none());
        assert_eq!(fx.files("app"), vec!["TIDE-10.md", "TIDE-11.md", "TIDE-12.md", ]);
        let keys: Vec<&str> = r.features[0].placed.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, vec!["a", "b", "c"]);
        assert_eq!(r.features[0].placed[0].id, "TIDE-10");
        assert_eq!(run.saves.borrow().len(), 3, "saved after each file");
        for id in ["TIDE-10", "TIDE-11", "TIDE-12"] {
            let s = fx.read("app", id);
            assert_eq!(s.frontmatter.status.as_deref(), Some("ready"));
            assert_eq!(s.frontmatter.roadmap_feature.as_deref(), Some("f-1"));
            assert_eq!(s.frontmatter.feature.as_deref(), Some("Sorting"));
        }
    }

    #[test]
    fn approval_uses_project_key() {
        // The production counter over a real project: a ticket on disk in `cli`, drafts in both components.
        let fx = Fx::new("project_key");
        crate::tests::keys_ticket(&fx.paths[1], "TIDE-5");
        let (db, gid) = crate::test_db_with_project("Tidepool", &fx.paths);
        let drafts = vec![draft("a", "Step A", "app", &[]), draft("b", "Step B", "cli", &["a"]), draft("c", "Step C", "app", &[])];
        let mut f = feature("f-1", "Sorting", Decision::Kept, drafts);
        f.components = vec!["app".into(), "cli".into()];
        let mut r = roadmap(vec![f]);
        let exists = |_: &Path| true;
        let taken = |_: &Path, _: &str| false;
        let b = Board { comps: &fx.comps, paths: &fx.paths, stories: &[], exists: &exists, slug_taken: &taken };
        let mut next_id = || crate::reserve_ids_in(&db, gid, 1).map(|mut v| v.remove(0));
        let mut save = |_: &Roadmap| Ok(());
        let out = approve(&mut r, "f-1", &b, &mut next_id, &mut save).unwrap();
        assert_eq!(out.written, vec!["TIDE-6", "TIDE-7", "TIDE-8"], "numbers continue across the two components");
        assert_eq!(fx.files("app"), vec!["TIDE-6.md", "TIDE-8.md"]);
        assert_eq!(fx.files("cli"), vec!["TIDE-5.md", "TIDE-7.md"]);
        assert_eq!(fx.read("cli", "TIDE-7").frontmatter.depends_on, vec!["TIDE-6"]);
        let placed: Vec<&str> = r.features[0].placed.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(placed, vec!["TIDE-6", "TIDE-7", "TIDE-8"]);
    }

    #[test]
    fn approve_writes_the_links() {
        let fx = Fx::new("links");
        let run = Run::new(&fx);
        let mut ds = three();
        ds[1].design_links = vec![crate::stories::DesignLink { url: "https://www.figma.com/design/x".into(), label: "Home".into() }];
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, ds)]);
        run.approve(&mut r).unwrap();
        let a = fx.read("app", "TIDE-10");
        let d = a.frontmatter.design.expect("design");
        assert_eq!(d.links, vec![crate::stories::DesignLink { url: "https://www.figma.com/design/x".into(), label: "Home".into() }]);
        assert!(d.figma_file.is_none() && d.frames.is_empty());
        assert!(fx.read("app", "TIDE-11").frontmatter.design.is_none());
    }

    #[test]
    fn the_files_hold_the_drafts_text_and_the_new_ids_in_depends_on() {
        let fx = Fx::new("text");
        let run = Run::new(&fx);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, three())]);
        run.approve(&mut r).unwrap();
        let a = fx.read("app", "TIDE-10");
        assert_eq!(a.frontmatter.title, "Step A");
        assert_eq!(a.frontmatter.depends_on, vec!["TIDE-3"], "a Board id stays as it is");
        assert_eq!(a.frontmatter.priority.as_deref(), Some("P1"));
        assert_eq!(a.frontmatter.component, vec!["app"], "the name, as it resolves to the root");
        assert!(a.body.contains("As a user, I want it."));
        assert_eq!(crate::stories::acceptance_criteria(&a.body), vec!["Given a, when b, then c"]);
        let b = fx.read("app", "TIDE-11");
        assert_eq!(b.frontmatter.depends_on, vec!["TIDE-10"], "a key becomes the placed id");
    }

    #[test]
    fn a_second_approval_writes_only_the_missing_ones() {
        let fx = Fx::new("second");
        let run = Run::new(&fx);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, three())]);
        run.fail_at.set(2);
        let first = run.approve(&mut r).unwrap();
        assert_eq!(first.written, vec!["TIDE-10"]);
        assert!(first.failed.as_deref().unwrap_or("").contains("number store broke"));
        assert_eq!(r.features[0].placed.len(), 1);
        run.fail_at.set(0);
        // The Board as it is now holds the first ticket.
        let mut stories = fx.base_stories();
        stories.push(fx.read("app", "TIDE-10"));
        let second = run.approve_with(&mut r, &stories, &fx.comps, &fx.paths).unwrap();
        assert_eq!(second.written, vec!["TIDE-11", "TIDE-12"]);
        assert!(second.failed.is_none());
        assert_eq!(fx.files("app"), vec!["TIDE-10.md", "TIDE-11.md", "TIDE-12.md"]);
        assert_eq!(fx.read("app", "TIDE-11").frontmatter.depends_on, vec!["TIDE-10"]);
        for id in ["TIDE-11", "TIDE-12"] {
            stories.push(fx.read("app", id));
        }
        let third = run.approve_with(&mut r, &stories, &fx.comps, &fx.paths).unwrap();
        assert!(third.written.is_empty() && third.found.is_empty());
        assert_eq!(fx.files("app").len(), 3);
    }

    #[test]
    fn a_ticket_whose_record_was_lost_is_found_again_not_written_twice() {
        let fx = Fx::new("lost");
        let run = Run::new(&fx);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, three())]);
        run.approve(&mut r).unwrap();
        // The record is lost; the Board now shows the files.
        let mut stories = fx.base_stories();
        for id in ["TIDE-10", "TIDE-11", "TIDE-12"] {
            let mut s = fx.read("app", id);
            s.frontmatter.component = vec![fx.paths[0].clone()];
            stories.push(s);
        }
        let mut lost = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, three())]);
        let out = run.approve_with(&mut lost, &stories, &fx.comps, &fx.paths).unwrap();
        assert!(out.written.is_empty());
        let mut found = out.found.clone();
        found.sort();
        assert_eq!(found, vec!["TIDE-10", "TIDE-11", "TIDE-12"]);
        assert_eq!(lost.features[0].placed.len(), 3);
        assert_eq!(fx.files("app").len(), 3, "nothing written twice");
    }

    /// M4: the read-back of every unplaced draft is a refusal before any number or file, and
    /// it names the ticket's title.
    #[test]
    fn a_draft_that_reads_back_differently_refuses_before_any_write() {
        let fx = Fx::new("readback");
        let run = Run::new(&fx);
        let mut bad = draft("b", "Step B", "app", &[]);
        // An HTML comment left open hides the Acceptance Criteria from the reader.
        bad.context = "Because.\n<!-- never closed".into();
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, vec![draft("a", "Step A", "app", &[]), bad])]);
        let before = r.clone();
        let e = run.approve(&mut r).unwrap_err();
        assert_eq!(e, "The ticket \"Step B\" cannot be written as it reads back differently.");
        assert!(fx.files("app").is_empty());
        assert_eq!(run.calls.get(), 0, "no number taken");
        assert!(run.saves.borrow().is_empty());
        assert_eq!(r, before);
    }

    /// Odd whitespace in every paragraph (trailing spaces, tabs, CRLF) is no refusal, and the
    /// file reads back with the draft's text.
    #[test]
    fn a_draft_with_odd_whitespace_is_approved() {
        let fx = Fx::new("whitespace");
        let run = Run::new(&fx);
        let mut d = draft("a", "Step A", "app", &[]);
        d.user_story = "As a user   \r\nI want\tit\t".into();
        d.context = "Because  \r\n\tindented\ttab\t\r\nend  ".into();
        d.ui_notes = "A sheet \t\r\nmore".into();
        d.data_contract = "GET /x\t\r\n{ }  ".into();
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, vec![d])]);
        let out = run.approve(&mut r).unwrap();
        assert_eq!(out.written, vec!["TIDE-10"]);
        assert!(out.failed.is_none());
        let s = fx.read("app", "TIDE-10");
        let para = |h: &str| crate::roadmap_tickets::read_paragraph(&s.body, h);
        assert_eq!(para("User Story").as_deref(), Some("As a user   \nI want\tit"));
        assert_eq!(para("Context").as_deref(), Some("Because  \n\tindented\ttab\t\nend"));
        assert_eq!(para("UI / Design Notes").as_deref(), Some("A sheet \t\nmore"));
        assert_eq!(para("Data / API Contract").as_deref(), Some("GET /x\t\n{ }"));
    }

    /// M5: a ticket found again is stored at once, so a refusal after it cannot lose the
    /// record and a later approval cannot write it twice.
    #[test]
    fn a_found_again_ticket_is_recorded_even_when_approval_is_then_refused() {
        let fx = Fx::new("foundrefused");
        let run = Run::new(&fx);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, vec![draft("a", "Step A", "app", &[])])]);
        assert_eq!(run.approve(&mut r).unwrap().written, vec!["TIDE-10"]);
        let saves = run.saves.borrow().len();
        // The record is lost, and a second draft depends on a ticket that left the Board.
        let mut stories = fx.base_stories();
        stories.push(fx.read("app", "TIDE-10"));
        let mut lost = roadmap(vec![feature(
            "f-1",
            "Sorting",
            Decision::Kept,
            vec![draft("a", "Step A", "app", &[]), draft("b", "Step B", "app", &["TIDE-77"])],
        )]);
        let e = run.approve_with(&mut lost, &stories, &fx.comps, &fx.paths).unwrap_err();
        assert_eq!(e, "TIDE-77 is no longer on the Board. Edit the ticket \"Step B\" that depends on it.");
        let stored = run.saves.borrow();
        assert_eq!(stored.len(), saves + 1, "the found record is saved");
        let placed = &stored.last().unwrap().features[0].placed;
        assert_eq!(placed.len(), 1);
        assert_eq!((placed[0].key.as_str(), placed[0].id.as_str()), ("a", "TIDE-10"));
        assert_eq!(lost.features[0].placed, *placed);
        assert_eq!(fx.files("app"), vec!["TIDE-10.md"]);
    }

    #[test]
    fn a_taken_story_name_takes_the_next_number() {
        let fx = Fx::new("taken");
        let run = Run::new(&fx);
        let dir = fx.base.join("app/.mezkaa/stories");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("TIDE-10.md"), "someone else's").unwrap();
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, vec![draft("a", "Step A", "app", &[])])]);
        let out = run.approve(&mut r).unwrap();
        assert_eq!(out.written, vec!["TIDE-11"]);
        assert_eq!(std::fs::read_to_string(dir.join("TIDE-10.md")).unwrap(), "someone else's");
    }

    #[test]
    fn a_taken_feature_slug_refuses_before_anything_is_written() {
        let fx = Fx::new("slug");
        let run = Run::new(&fx);
        run.taken.set(true);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, three())]);
        let before = r.clone();
        let e = run.approve(&mut r).unwrap_err();
        assert_eq!(e, "A feature named \"Sorting\" already exists in app. Rename this one first.");
        assert!(fx.files("app").is_empty());
        assert_eq!(r, before);
        assert_eq!(run.calls.get(), 0);
        assert!(run.saves.borrow().is_empty());
    }

    #[test]
    fn a_board_feature_of_the_same_name_that_never_ran_refuses() {
        let fx = Fx::new("boardname");
        let run = Run::new(&fx);
        let mut stories = fx.base_stories();
        let mut ten = fx.story("TIDE-10", "Find duplicates", "app", None);
        ten.frontmatter.feature = Some("Duplicate finder".into());
        ten.frontmatter.status = Some("ready".into());
        stories.push(ten);
        let mut r = roadmap(vec![feature("f-1", "Duplicate finder", Decision::Kept, vec![draft("a", "Step A", "app", &[])])]);
        let before = r.clone();
        let e = run.approve_with(&mut r, &stories, &fx.comps, &fx.paths).unwrap_err();
        assert_eq!(e, "A feature named \"Duplicate finder\" already exists in app. Rename this one first.");
        assert!(fx.files("app").is_empty());
        assert_eq!(r, before);
        assert_eq!(run.calls.get(), 0);
        assert!(run.saves.borrow().is_empty());
        // Another roadmap feature's ticket of that name refuses too; this feature's own does not.
        stories.last_mut().unwrap().frontmatter.roadmap_feature = Some("f-2".into());
        assert!(run.approve_with(&mut r, &stories, &fx.comps, &fx.paths).is_err());
        stories.last_mut().unwrap().frontmatter.roadmap_feature = Some("f-1".into());
        let out = run.approve_with(&mut r, &stories, &fx.comps, &fx.paths).unwrap();
        assert_eq!(out.written, vec!["TIDE-11"]);
    }

    #[test]
    fn a_reference_deleted_since_the_draft_was_read_is_not_written() {
        let fx = Fx::new("refs");
        std::fs::create_dir_all(fx.base.join("app/Sources")).unwrap();
        std::fs::write(fx.base.join("app/Sources/A.swift"), "let a = 1\n").unwrap();
        let run = Run::new(&fx);
        run.gone.borrow_mut().push(fx.base.join("app/Sources/Gone.swift"));
        let mut d = draft("a", "Step A", "app", &[]);
        d.references = vec!["Sources/A.swift".into(), "Sources/Gone.swift".into()];
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, vec![d])]);
        let out = run.approve(&mut r).unwrap();
        assert_eq!(out.written, vec!["TIDE-10"]);
        let s = fx.read("app", "TIDE-10");
        assert!(s.body.contains("Read first: `Sources/A.swift`"), "{}", s.body);
        assert!(!s.body.contains("Gone.swift"), "{}", s.body);
    }

    #[test]
    fn a_gone_depends_on_ticket_refuses_with_its_id() {
        let fx = Fx::new("gonedep");
        let run = Run::new(&fx);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, vec![draft("a", "Step A", "app", &["TIDE-77"])])]);
        let e = run.approve(&mut r).unwrap_err();
        assert_eq!(e, "TIDE-77 is no longer on the Board. Edit the ticket \"Step A\" that depends on it.");
        assert!(fx.files("app").is_empty());
    }

    #[test]
    fn a_board_ticket_with_a_drafts_title_refuses() {
        let fx = Fx::new("title");
        let run = Run::new(&fx);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, vec![draft("a", "sort  by SIZE", "app", &[])])]);
        let e = run.approve(&mut r).unwrap_err();
        assert_eq!(e, "\"sort  by SIZE\": repeats the ticket TIDE-3");
        assert!(fx.files("app").is_empty());
        // The feature's own earlier ticket on the Board is not a clash.
        let mut stories = fx.base_stories();
        stories.push(fx.story("TIDE-20", "Own", "app", Some("f-1")));
        let mut r2 = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, vec![draft("a", "Own", "app", &[])])]);
        let out = run.approve_with(&mut r2, &stories, &fx.comps, &fx.paths).unwrap();
        assert_eq!(out.found, vec!["TIDE-20"]);
    }

    #[test]
    fn a_gone_component_folder_refuses() {
        let fx = Fx::new("folder");
        let run = Run::new(&fx);
        run.gone.borrow_mut().push(fx.comps[0].root.clone());
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, three())]);
        let e = run.approve(&mut r).unwrap_err();
        assert_eq!(e, folder_gone(&fx.comps[0]));
        assert!(fx.files("app").is_empty());
    }

    #[test]
    fn an_undecided_or_dropped_feature_refuses() {
        let fx = Fx::new("decision");
        let run = Run::new(&fx);
        for d in [Decision::Undecided, Decision::Dropped] {
            let mut r = roadmap(vec![feature("f-1", "Sorting", d, three())]);
            assert_eq!(run.approve(&mut r), Err("Keep the feature first.".to_string()));
        }
        let mut r = roadmap(vec![feature("f-2", "Other", Decision::Kept, three())]);
        assert_eq!(run.approve(&mut r), Err("That feature is gone. Reload the roadmap.".to_string()));
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, Vec::new())]);
        assert_eq!(run.approve(&mut r), Err("This feature has no tickets to approve.".to_string()));
        assert!(fx.files("app").is_empty());
    }

    #[test]
    fn a_failed_write_keeps_the_ones_written_and_says_why() {
        let fx = Fx::new("failed");
        let run = Run::new(&fx);
        run.save_fail_at.set(2);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, three())]);
        let out = run.approve(&mut r).unwrap();
        assert_eq!(out.written, vec!["TIDE-10", "TIDE-11"]);
        assert!(out.failed.as_deref().unwrap_or("").contains("disk full"));
        assert_eq!(r.features[0].placed.len(), 2);
        assert_eq!(fx.files("app").len(), 2, "the third was never started");
    }

    #[test]
    fn a_component_named_as_two_folders_share_is_written_as_its_path() {
        let fx = Fx::new("twin");
        let other = fx.base.join("other").join("app");
        std::fs::create_dir_all(&other).unwrap();
        // "app" resolves to the first folder of that name; this component is the second.
        let comps = vec![Comp { name: "app".into(), root: other.clone() }];
        let paths = vec![fx.paths[0].clone(), other.to_string_lossy().into_owned()];
        let run = Run::new(&fx);
        let mut r = roadmap(vec![feature("f-1", "Sorting", Decision::Kept, vec![draft("a", "Step A", "app", &[])])]);
        let out = run.approve_with(&mut r, &[], &comps, &paths).unwrap();
        assert_eq!(out.written, vec!["TIDE-1"]);
        let s = crate::stories::parse_story_file(&other.join(".mezkaa/stories/TIDE-1.md")).unwrap();
        assert_eq!(s.frontmatter.component, vec![other.to_string_lossy().into_owned()]);
        assert!(fx.files("app").is_empty());
    }

    #[test]
    fn a_second_component_never_gets_an_id_the_first_has() {
        let fx = Fx::new("across");
        let run = Run::new(&fx);
        let stories = vec![fx.story("TIDE-7", "Seven", "app", None)];
        let mut r = roadmap(vec![Feature {
            components: Vec::new(),
            ..feature("f-1", "Sorting", Decision::Kept, vec![draft("a", "Step A", "cli", &[])])
        }]);
        let out = run.approve_with(&mut r, &stories, &fx.comps, &fx.paths).unwrap();
        assert_eq!(out.written, vec!["TIDE-8"]);
        assert_eq!(fx.files("cli"), vec!["TIDE-8.md"]);
    }

    #[test]
    fn a_dependency_on_a_placed_ticket_replaced_by_a_stranger_refuses() {
        let fx = Fx::new("stranger");
        let run = Run::new(&fx);
        let mut f = feature("f-1", "Sorting", Decision::Kept, vec![draft("a", "Step A", "app", &[]), draft("b", "Step B", "app", &["a"])]);
        f.placed.push(Placed { key: "a".into(), id: "TIDE-10".into(), component: "app".into(), title: "Step A".into() });
        let mut r = roadmap(vec![f]);
        for rf in [None, Some("f-2")] {
            let mut stories = fx.base_stories();
            stories.push(fx.story("TIDE-10", "Something else", "app", rf));
            let e = run.approve_with(&mut r, &stories, &fx.comps, &fx.paths).unwrap_err();
            assert_eq!(e, "TIDE-10 is no longer on the Board. Edit the ticket \"Step B\" that depends on it.");
        }
        assert!(fx.files("app").is_empty());
        // Its own ticket on the Board resolves.
        let mut stories = fx.base_stories();
        stories.push(fx.story("TIDE-10", "Step A", "app", Some("f-1")));
        let out = run.approve_with(&mut r, &stories, &fx.comps, &fx.paths).unwrap();
        assert_eq!(out.written, vec!["TIDE-11"]);
    }
}
