//! State of the Backup sheet's forms: what the user has typed and chosen,
//! what is running, and the outcome of the last step.

use std::collections::BTreeMap;

use iced::Task;

use crate::sources::backup::{Backup, Counts, remote_counts};
use crate::sources::backup_ops::{
    self as ops, HostFiles, Kind, NewTarget, RemovableDisk, UsbOutcome,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Overview,
    Keep,
    UsbKey,
    Add,
}

impl View {
    pub const ALL: [View; 4] = [View::Overview, View::Keep, View::UsbKey, View::Add];

    pub fn label(self) -> &'static str {
        match self {
            View::Overview => "OVERVIEW",
            View::Keep => "KEEP",
            View::UsbKey => "USB KEY",
            View::Add => "ADD TARGET",
        }
    }
}

/// Something the user can type into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// Local hourly, daily, weekly copies.
    Local(usize),
    /// Remote daily, weekly, monthly copies of the selected target.
    Remote(usize),
    /// The pool passphrase for the USB key.
    Pass,
    /// The new target's name.
    Name,
    /// The new target's typed fields.
    Text(usize),
    /// The new target's daily, weekly, monthly copies.
    NewKeep(usize),
}

impl Field {
    fn is_count(self) -> bool {
        matches!(self, Field::Local(_) | Field::Remote(_) | Field::NewKeep(_))
    }
}

pub const LOCAL_MAX: Counts = [168, 90, 52];
pub const REMOTE_MAX: Counts = [90, 52, 60];
/// What the distribution keeps when nothing else is set.
pub const LOCAL_DEFAULT: Counts = [24, 14, 8];
pub const REMOTE_NEW: Counts = [7, 4, 6];

/// A click on one of the forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    View(View),
    Focus(Field),
    Step(Field, i32),
    SaveKeep,
    Rebuild,
    ListDisks,
    PickDisk(usize),
    WriteKey,
    EraseKey,
    Cancel,
    Kind(usize),
    SignIn,
    KeySaved,
    Add,
}

/// The outcome of a step that ran in the background.
#[derive(Debug, Clone)]
pub enum Event {
    Saved(Result<String, String>),
    Rebuilt(Result<String, String>),
    Disks(Result<Vec<RemovableDisk>, String>),
    UsbKey(Result<UsbOutcome, String>),
    SignedIn(Result<String, String>),
    Added(Result<String, String>),
    Paste(Option<String>),
}

#[derive(Debug, Clone)]
pub enum Key {
    Char(String),
    Backspace,
    Tab(bool),
    Enter,
    Escape,
    Up,
    Down,
    Paste,
}

#[derive(Debug, Default)]
pub struct Ui {
    pub view: View,
    pub focus: Option<Field>,
    /// A counter that got focus is replaced by the first digit typed.
    fresh: bool,
    pub local: Option<Counts>,
    pub remote: BTreeMap<String, Counts>,
    /// Retention changed on the sheet and not yet written.
    pub dirty: bool,
    /// Settings were written; the rebuild is offered.
    pub rebuild: bool,
    pub disks: Vec<RemovableDisk>,
    pub disk: Option<usize>,
    pub pass: String,
    /// The chosen stick has no ZFSKEY partition; erasing it is offered.
    pub confirm_erase: bool,
    pub kind: Option<Kind>,
    pub name: String,
    pub text: [String; 4],
    pub section: Option<String>,
    pub new_keep: Counts,
    /// The new target's recovery key, shown until the target is added.
    pub key: Option<String>,
    pub key_saved: bool,
    pub add_disk: Option<usize>,
    pub working: Option<&'static str>,
    pub status: Option<(String, bool)>,
}

fn clamp_add(v: u32, d: i32, max: u32) -> u32 {
    (i64::from(v) + i64::from(d)).clamp(0, i64::from(max)) as u32
}

impl Ui {
    /// Takes the values in effect for anything the user has not edited.
    pub fn sync(&mut self, b: &Backup) {
        if self.local.is_none() {
            self.local = Some(b.local_keep.unwrap_or(LOCAL_DEFAULT));
        }
        for j in &b.jobs {
            self.remote
                .entry(j.name.clone())
                .or_insert_with(|| remote_counts(&j.keep));
        }
    }

    pub fn wants_keys(&self) -> bool {
        self.focus.is_some()
    }

    fn count_mut(&mut self, f: Field, sel: Option<&str>) -> Option<(&mut u32, u32)> {
        match f {
            Field::Local(i) => {
                let c = self.local.get_or_insert(LOCAL_DEFAULT);
                Some((c.get_mut(i)?, LOCAL_MAX[i]))
            }
            Field::Remote(i) => {
                let c = self.remote.get_mut(sel?)?;
                Some((c.get_mut(i)?, REMOTE_MAX[i]))
            }
            Field::NewKeep(i) => Some((self.new_keep.get_mut(i)?, REMOTE_MAX[i])),
            _ => None,
        }
    }

    fn text_mut(&mut self, f: Field) -> Option<&mut String> {
        match f {
            Field::Pass => Some(&mut self.pass),
            Field::Name => Some(&mut self.name),
            Field::Text(i) => self.text.get_mut(i),
            _ => None,
        }
    }

    fn fail(&mut self, e: impl Into<String>) {
        self.working = None;
        self.status = Some((e.into(), true));
    }

    fn done(&mut self, m: impl Into<String>) {
        self.working = None;
        self.status = Some((m.into(), false));
    }

    /// The fields of the current view, in Tab order.
    fn order(&self) -> Vec<Field> {
        match self.view {
            View::Overview => Vec::new(),
            View::Keep => (0..3)
                .map(Field::Local)
                .chain((0..3).map(Field::Remote))
                .collect(),
            View::UsbKey => vec![Field::Pass],
            View::Add => {
                let n = self.kind.map_or(0, |k| k.fields().len());
                std::iter::once(Field::Name)
                    .chain((0..n).map(Field::Text))
                    .chain((0..3).map(Field::NewKeep))
                    .collect()
            }
        }
    }

    /// The target the KEEP view edits.
    pub fn selected(b: &Backup, sel: usize) -> Option<&str> {
        b.jobs
            .get(sel.min(b.jobs.len().saturating_sub(1)))
            .map(|j| j.name.as_str())
    }

    /// The new target as typed so far.
    pub fn new_target(&self, b: &Backup) -> Option<NewTarget> {
        let kind = self.kind?;
        Some(NewTarget {
            name: self.name.clone(),
            kind,
            fields: self.text.clone(),
            disk: self
                .add_disk
                .and_then(|i| self.disks.get(i))
                .map(|d| (d.path.clone(), d.size)),
            section: self.section.clone(),
            keep: self.new_keep,
            key: self.key.clone().unwrap_or_default(),
            host: b.host.name.clone(),
            datasets: b
                .datasets
                .iter()
                .filter(|d| {
                    !d.name.is_empty() && (d.mountpoint == "/home" || d.mountpoint == "/persist")
                })
                .map(|d| (d.name.clone(), d.mountpoint.clone()))
                .collect(),
        })
    }

    /// Why ADD is not offered yet, if it is not.
    pub fn add_blocker(&self, b: &Backup) -> Option<String> {
        let t = self.new_target(b)?;
        if b.jobs.iter().any(|j| j.name == t.name) {
            return Some(format!("a target named {} exists", t.name));
        }
        if let Err(e) = ops::check_target(&t) {
            return Some(e);
        }
        if let Err(e) = HostFiles::new(b) {
            return Some(e);
        }
        (!self.key_saved).then(|| "confirm that you saved the recovery key".into())
    }

    /// The retention edits the KEEP view would write.
    pub fn keep_edits(&self, b: &Backup) -> Vec<ops::Edit> {
        let mut out = Vec::new();
        if let Some(c) = self.local
            && Some(c) != b.local_keep
        {
            out.push(ops::local_keep_edit(c));
        }
        for j in &b.jobs {
            if let Some(c) = self.remote.get(&j.name)
                && *c != remote_counts(&j.keep)
            {
                out.push(ops::remote_keep_edit(&j.name, *c));
            }
        }
        out
    }

    fn unique_name(base: &str, b: &Backup) -> String {
        let taken = |n: &str| b.jobs.iter().any(|j| j.name == n);
        if !taken(base) {
            return base.to_owned();
        }
        (2..100)
            .map(|i| format!("{base}{i}"))
            .find(|n| !taken(n))
            .unwrap_or_else(|| base.to_owned())
    }

    pub fn act(&mut self, a: Act, b: Option<&Backup>, sel: usize) -> Task<Event> {
        if let Act::View(v) = a {
            self.view = v;
            self.focus = None;
            self.status = None;
            if matches!(v, View::UsbKey) && self.working.is_none() {
                self.working = Some("LOOKING FOR REMOVABLE DISKS…");
                return Task::perform(ops::removable_disks(), Event::Disks);
            }
            return Task::none();
        }
        let Some(b) = b else { return Task::none() };
        if self.working.is_some() {
            return Task::none();
        }
        let selected = Self::selected(b, sel).map(str::to_owned);
        match a {
            Act::View(_) => Task::none(),
            Act::Focus(f) => {
                self.focus = Some(f);
                self.fresh = f.is_count();
                Task::none()
            }
            Act::Step(f, d) => {
                if let Some((v, max)) = self.count_mut(f, selected.as_deref()) {
                    *v = clamp_add(*v, d, max);
                    self.dirty |= !matches!(f, Field::NewKeep(_));
                }
                Task::none()
            }
            Act::SaveKeep => {
                let edits = self.keep_edits(b);
                if edits.is_empty() {
                    self.done("nothing changed");
                    return Task::none();
                }
                match HostFiles::new(b) {
                    Ok(files) => {
                        self.working = Some("WRITING panel.nix…");
                        Task::perform(ops::write_settings(files, edits), Event::Saved)
                    }
                    Err(e) => {
                        self.fail(e);
                        Task::none()
                    }
                }
            }
            Act::Rebuild => match HostFiles::new(b) {
                Ok(files) => {
                    self.working =
                        Some("BUILDING THE SYSTEM, THEN SWITCHING… THIS CAN TAKE MINUTES");
                    Task::perform(ops::rebuild(files), Event::Rebuilt)
                }
                Err(e) => {
                    self.fail(e);
                    Task::none()
                }
            },
            Act::ListDisks => {
                self.working = Some("LOOKING FOR REMOVABLE DISKS…");
                Task::perform(ops::removable_disks(), Event::Disks)
            }
            Act::PickDisk(i) => {
                if self.view == View::Add {
                    self.add_disk = Some(i);
                } else {
                    self.disk = Some(i);
                    self.confirm_erase = false;
                }
                Task::none()
            }
            Act::EraseKey if !self.confirm_erase => Task::none(),
            Act::WriteKey | Act::EraseKey => {
                let Some(d) = self.disk.and_then(|i| self.disks.get(i)).cloned() else {
                    self.fail("choose a stick");
                    return Task::none();
                };
                if self.pass.is_empty() {
                    self.fail("type the pool passphrase");
                    return Task::none();
                }
                let erase = (a == Act::EraseKey).then_some(d.size);
                self.focus = None;
                self.working = Some(if erase.is_some() {
                    "ERASING THE STICK, THEN SEALING AND WRITING THE KEY…"
                } else {
                    "CHECKING THE PASSPHRASE, SEALING AND WRITING THE KEY…"
                });
                Task::perform(
                    ops::usb_key(d.path, erase, self.pass.clone()),
                    Event::UsbKey,
                )
            }
            Act::Cancel => {
                self.confirm_erase = false;
                Task::none()
            }
            Act::Kind(i) => {
                let Some(k) = Kind::ALL.get(i).copied() else {
                    return Task::none();
                };
                if self.kind != Some(k) {
                    self.kind = Some(k);
                    self.name = Self::unique_name(k.name(), b);
                    self.text = Default::default();
                    self.section = None;
                    self.add_disk = None;
                    self.new_keep = REMOTE_NEW;
                    self.focus = None;
                }
                if self.key.is_none() {
                    match ops::recovery_key() {
                        Ok(k) => self.key = Some(k),
                        Err(e) => self.fail(e),
                    }
                    self.key_saved = false;
                }
                if k == Kind::Disk {
                    self.working = Some("LOOKING FOR REMOVABLE DISKS…");
                    return Task::perform(ops::removable_disks(), Event::Disks);
                }
                Task::none()
            }
            Act::SignIn => match self.kind {
                Some(k) if k.web().is_some() => {
                    self.working = Some("WAITING FOR THE SIGN-IN WINDOW…");
                    Task::perform(ops::web_signin(k), Event::SignedIn)
                }
                _ => Task::none(),
            },
            Act::KeySaved => {
                self.key_saved = !self.key_saved;
                Task::none()
            }
            Act::Add => {
                if let Some(e) = self.add_blocker(b) {
                    self.fail(e);
                    return Task::none();
                }
                let (Some(t), Ok(files)) = (self.new_target(b), HostFiles::new(b)) else {
                    return Task::none();
                };
                self.focus = None;
                self.working = Some(if t.disk.is_some() {
                    "SAVING THE KEY, ERASING THE DISK, WRITING panel.nix…"
                } else {
                    "SIGNING IN, SAVING THE SECRETS, WRITING panel.nix…"
                });
                Task::perform(ops::add_target(files, t), Event::Added)
            }
        }
    }

    /// Handles a finished step; returns true when the sheet should re-read.
    pub fn event(&mut self, e: Event) -> bool {
        match e {
            Event::Saved(r) => match r {
                Ok(m) => {
                    self.done(m);
                    self.dirty = false;
                    self.rebuild = true;
                }
                Err(e) => self.fail(e),
            },
            Event::Rebuilt(r) => {
                match r {
                    Ok(m) => {
                        self.done(m);
                        self.rebuild = false;
                        // Read the retention in effect again.
                        self.local = None;
                        self.remote.clear();
                    }
                    Err(e) => self.fail(e),
                }
                return true;
            }
            Event::Disks(r) => match r {
                Ok(d) => {
                    self.working = None;
                    if d != self.disks {
                        self.disk = None;
                        self.add_disk = None;
                        self.confirm_erase = false;
                    }
                    self.disks = d;
                }
                Err(e) => self.fail(e),
            },
            Event::UsbKey(r) => match r {
                Ok(UsbOutcome::Written(m)) => {
                    self.done(m);
                    self.pass.clear();
                    self.confirm_erase = false;
                }
                Ok(UsbOutcome::NeedsErase) => {
                    self.working = None;
                    self.status = None;
                    self.confirm_erase = true;
                }
                Err(e) => {
                    self.confirm_erase = false;
                    self.fail(e);
                }
            },
            Event::SignedIn(r) => match r {
                Ok(s) => {
                    self.section = Some(s);
                    self.done("signed in");
                }
                Err(e) => self.fail(e),
            },
            Event::Added(r) => {
                match r {
                    Ok(m) => {
                        self.done(m);
                        // The key is never shown again; the form starts over.
                        self.kind = None;
                        self.key = None;
                        self.key_saved = false;
                        self.text = Default::default();
                        self.section = None;
                        self.add_disk = None;
                        self.rebuild = true;
                    }
                    Err(e) => self.fail(e),
                }
                return true;
            }
            Event::Paste(Some(s)) => {
                if let Some(t) = self.focus.and_then(|f| self.text_mut(f)) {
                    let line = s.lines().next().unwrap_or("");
                    t.extend(line.chars().filter(|c| !c.is_control()).take(256));
                }
            }
            Event::Paste(None) => {}
        }
        false
    }

    pub fn key(&mut self, k: Key, b: Option<&Backup>, sel: usize) -> Task<Event> {
        let Some(f) = self.focus else {
            return Task::none();
        };
        let selected = b.and_then(|b| Self::selected(b, sel)).map(str::to_owned);
        match k {
            Key::Escape | Key::Enter => {
                self.focus = None;
                if matches!(k, Key::Enter) && f == Field::Pass {
                    return self.act(Act::WriteKey, b, sel);
                }
            }
            Key::Tab(back) => {
                let order = self.order();
                let i = order.iter().position(|x| *x == f).unwrap_or(0);
                let n = order.len().max(1);
                let next = if back { (i + n - 1) % n } else { (i + 1) % n };
                self.focus = order.get(next).copied();
                self.fresh = self.focus.is_some_and(Field::is_count);
            }
            Key::Up | Key::Down => {
                let d = if matches!(k, Key::Up) { 1 } else { -1 };
                return self.act(Act::Step(f, d), b, sel);
            }
            Key::Paste => {
                if self.text_mut(f).is_some() {
                    return iced::clipboard::read().map(Event::Paste);
                }
            }
            Key::Backspace => {
                if let Some(t) = self.text_mut(f) {
                    t.pop();
                } else if let Some((v, _)) = self.count_mut(f, selected.as_deref()) {
                    *v /= 10;
                    self.fresh = false;
                    self.dirty |= !matches!(f, Field::NewKeep(_));
                }
            }
            Key::Char(s) => {
                if f.is_count() {
                    let fresh = std::mem::replace(&mut self.fresh, false);
                    for d in s.chars().filter_map(|c| c.to_digit(10)) {
                        if let Some((v, max)) = self.count_mut(f, selected.as_deref()) {
                            let base = if fresh { 0 } else { *v };
                            *v = base.saturating_mul(10).saturating_add(d).min(max);
                        }
                    }
                    self.dirty |= !matches!(f, Field::NewKeep(_));
                } else if let Some(t) = self.text_mut(f)
                    && t.chars().count() < 256
                {
                    t.extend(s.chars().filter(|c| !c.is_control()));
                }
            }
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::backup::Job;

    fn backup() -> Backup {
        Backup {
            jobs: vec![Job {
                name: "nas".into(),
                keep: vec!["--keep-daily 7".into()],
                ..Default::default()
            }],
            local_keep: Some([24, 14, 8]),
            ..Default::default()
        }
    }

    #[test]
    fn counters_take_typed_digits_and_steps() {
        let b = backup();
        let mut ui = Ui::default();
        ui.sync(&b);
        let _ = ui.act(Act::Focus(Field::Local(0)), Some(&b), 0);
        let _ = ui.key(Key::Char("3".into()), Some(&b), 0);
        let _ = ui.key(Key::Char("6".into()), Some(&b), 0);
        assert_eq!(ui.local, Some([36, 14, 8]));
        let _ = ui.key(Key::Char("9".into()), Some(&b), 0);
        assert_eq!(ui.local.map(|c| c[0]), Some(LOCAL_MAX[0]));
        let _ = ui.act(Act::Step(Field::Remote(1), 2), Some(&b), 0);
        let _ = ui.act(Act::Step(Field::Remote(0), -10), Some(&b), 0);
        assert_eq!(ui.remote.get("nas"), Some(&[0, 2, 0]));
        let edits = ui.keep_edits(&b);
        assert_eq!(edits.len(), 2);
        assert!(ui.dirty);
    }

    #[test]
    fn unchanged_retention_writes_nothing() {
        let b = backup();
        let mut ui = Ui::default();
        ui.sync(&b);
        assert!(ui.keep_edits(&b).is_empty());
    }

    #[test]
    fn the_recovery_key_is_dropped_once_added() {
        let b = backup();
        let mut ui = Ui::default();
        let _ = ui.act(Act::Kind(1), Some(&b), 0);
        assert_eq!(ui.name, "nas2", "a free name");
        assert!(ui.key.is_some());
        assert_eq!(
            ui.add_blocker(&b).as_deref(),
            Some("the host is a name or address, with :port if needed")
        );
        ui.event(Event::Added(Ok("added".into())));
        assert!(ui.key.is_none() && ui.kind.is_none() && ui.rebuild);
    }

    #[test]
    fn a_stick_without_key_partition_asks_first() {
        let mut ui = Ui::default();
        ui.event(Event::UsbKey(Ok(UsbOutcome::NeedsErase)));
        assert!(ui.confirm_erase);
        ui.event(Event::Disks(Ok(vec![RemovableDisk {
            path: "/dev/sdc".into(),
            model: String::new(),
            size: 1,
            has_key: false,
            mounted: false,
        }])));
        assert!(!ui.confirm_erase, "a changed disk list asks again");
    }
}
