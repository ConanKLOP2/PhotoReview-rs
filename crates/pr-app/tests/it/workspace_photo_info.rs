//! The Info panel (view model level, no window). Rust-only, no C# counterpart. Photos under a `TempRoot`; the sidecars
//! are a map in memory, the XMP inside a JPEG is in the file. A click is a pointer outcome on an item of the panel.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter, RatingStore, WriteReport, WriteRequest};
use pr_app::input::feature_keys::FeatureKey;
use pr_app::input::primitives::{PointD, RectD};
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::localization::photo_info_texts;
use pr_app::viewmodels::main::{PhotoInfoRead, SlideTimer, SlideshowSettings, SlideshowStore, WorkspaceStore};
use pr_app::workspace::builder::{Built, HEADER_INDEX, PanelBuilder};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, photo_info};
use pr_app::workspace::scene::{ItemKind, SceneItem, WidgetId};
use pr_core::metadata::{Replaced, SidecarError, TextEdit, TextError, TextField, TextValues, XmpChange, XmpMetadata};
use pr_core::settings::metadata_settings::MetadataTemplate;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};

use crate::support;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// The sidecars by file name, and every write asked for.
#[derive(Default)]
struct Disk {
    texts: Mutex<HashMap<String, TextValues>>,
    /// Files that cannot be read just now.
    locked: Mutex<HashSet<String>>,
    writes: Mutex<Vec<(String, TextEdit)>>,
    /// The JPEG files that writes were also meant for.
    jpegs: Mutex<Vec<String>>,
}

impl Disk {
    fn set(&self, name: &str, field: TextField, values: &[&str]) {
        lock(&self.texts).entry(name.to_owned()).or_default().values[field.index()] = owned(values);
    }

    fn values(&self, name: &str, field: TextField) -> Vec<String> {
        lock(&self.texts)
            .get(name)
            .map(|texts| texts.get(field).to_vec())
            .unwrap_or_default()
    }

    fn writes(&self) -> Vec<(String, TextEdit)> {
        lock(&self.writes).clone()
    }
}

impl MetadataWriter for Disk {
    fn write_places(&self, photo: &str, request: &WriteRequest<'_>) -> WriteReport {
        if let Some(jpeg) = request.jpeg {
            lock(&self.jpegs).push(MainEnv::leaf(jpeg.path));
        }
        WriteReport {
            sidecar: Some(self.write(photo, request.change, request.expected)),
            jpeg: None,
            rewritten: None,
        }
    }

    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        let XmpChange::Text(edit) = change else {
            return Ok(Replaced::Nothing);
        };
        let name = MainEnv::leaf(photo);
        lock(&self.writes).push((name.clone(), edit.clone()));
        let mut texts = lock(&self.texts);
        let held = texts.entry(name).or_default();
        if edit.narrowed(held).1 {
            return Err(MetadataFailure::Sidecar(SidecarError::HeldBack));
        }
        let old: Vec<(TextField, Vec<String>)> = edit
            .set
            .iter()
            .map(|(field, _)| (*field, held.get(*field).to_vec()))
            .collect();
        if old == edit.set {
            return Ok(Replaced::Nothing);
        }
        for (field, values) in &edit.set {
            held.values[field.index()] = values.clone();
        }
        Ok(Replaced::Value {
            previous: XmpChange::Text(TextEdit {
                set: old,
                only_if: Vec::new(),
            }),
            written: XmpChange::Text(edit.clone()),
        })
    }

    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        let name = MainEnv::leaf(photo);
        if lock(&self.locked).contains(&name) {
            return None;
        }
        Some(XmpMetadata {
            text: lock(&self.texts)
                .get(&name)
                .filter(|texts| **texts != TextValues::default())
                .cloned()
                .map(Arc::new),
            ..XmpMetadata::default()
        })
    }
}

fn owned(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn one_field(name: &str, field: TextField, values: &[&str]) -> (String, TextEdit) {
    let edit = TextEdit {
        set: vec![(field, owned(values))],
        only_if: Vec::new(),
    };
    (name.to_owned(), edit)
}

/// A JPEG that holds only the XMP `properties`.
fn jpeg_with_xmp(properties: &str) -> Vec<u8> {
    let packet = format!(
        concat!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
            r#"<rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/" "#,
            r#"xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/">{}</rdf:Description></rdf:RDF></x:xmpmeta>"#
        ),
        properties
    );
    let header = b"http://ns.adobe.com/xap/1.0/\0";
    let length = u16::try_from(2 + header.len() + packet.len()).expect("one segment");
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend_from_slice(&length.to_be_bytes());
    jpeg.extend_from_slice(header);
    jpeg.extend_from_slice(packet.as_bytes());
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    jpeg
}

const EMBEDDED: &str = concat!(
    r#"<dc:title><rdf:Alt><rdf:li xml:lang="x-default">Inside</rdf:li></rdf:Alt></dc:title>"#,
    "<photoshop:City>Hue</photoshop:City>"
);

struct Rig {
    env: MainEnv,
    disk: Arc<Disk>,
    folder: String,
    visible: Vec<PanelKind>,
}

impl Rig {
    /// `count` photos `0.jpg`, `1.jpg`, ... in the workspace, not opened yet. Each has a RAW beside it, so that it gets
    /// a sidecar; RAW support is off, so the RAWs are no photos of the list.
    fn unopened(count: usize, rating: bool, setup: impl FnOnce(&Disk)) -> Self {
        let mut env = MainEnv::with_options(EnvOptions {
            settings: Box::new(|settings| settings.raw_support_enabled = false),
            ..EnvOptions::default()
        });
        let disk = Arc::new(Disk::default());
        setup(&disk);
        env.vm.set_metadata_writer(disk.clone(), rating);
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let names: Vec<String> = (0..count).map(|at| format!("{at}.jpg")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (folder, _) = env.images("album", &names);
        for at in 0..count {
            env.add_image(&folder, &format!("{at}.arw"));
        }
        Self {
            env,
            disk,
            folder,
            visible: vec![PanelKind::PhotoInfo],
        }
    }

    fn new(count: usize, setup: impl FnOnce(&Disk)) -> Self {
        let mut rig = Self::unopened(count, true, setup);
        rig.open();
        rig
    }

    fn open(&mut self) {
        let folder = self.folder.clone();
        self.env.open(&folder);
        self.refresh();
    }

    /// Opens the folder, but holds the worker of the sidecars back.
    fn open_unread(&mut self) {
        let folder = self.folder.clone();
        self.env.vm.open_folder(&folder, None).expect("open");
        self.env
            .settle_holding("the photo to be presented", &["metadata-write"], |_| false);
    }

    /// What a refresh of the window does until nothing moves.
    fn refresh(&mut self) {
        for _ in 0..3 {
            self.env.settle();
            self.env.vm.want_panels(&self.visible);
        }
        self.env.settle();
    }

    fn revision(&self) -> u64 {
        self.env.vm.workspace_revisions().panels[PanelKind::PhotoInfo as usize]
    }

    fn snapshot(&self) -> photo_info::Snapshot {
        match panels::read(PanelKind::PhotoInfo, &self.env.vm, &ShellSnapshot::default()) {
            PanelSnapshot::PhotoInfo(snapshot) => snapshot,
            other => panic!("{other:?}"),
        }
    }

    fn built_in(&self, language: &str) -> Built {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::PhotoInfo.owner(), area, language);
        panels::build(&PanelSnapshot::PhotoInfo(self.snapshot()), &mut builder);
        builder.finish(false)
    }

    /// The texts of the photo's part, under the header, top to bottom.
    fn texts(&self) -> Vec<String> {
        self.texts_where(|index| index < TEMPLATE_PART)
    }

    fn texts_where(&self, part: impl Fn(u32) -> bool) -> Vec<String> {
        self.built_in("en")
            .items
            .iter()
            .filter(|item| item.id.index != HEADER_INDEX && part(item.id.index))
            .filter_map(|item| match &item.kind {
                ItemKind::Label { text } | ItemKind::Button { text, .. } | ItemKind::Row { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// The panel shows `text`, in one row or wrapped into several.
    fn says(&self, text: &str) -> bool {
        self.texts().join(" ").contains(text)
    }

    fn item(&self, text: &str) -> SceneItem {
        let built = self.built_in("en");
        let found = built.items.iter().find(|item| match &item.kind {
            ItemKind::Label { text: found } | ItemKind::Button { text: found, .. } | ItemKind::Row { text: found } => {
                found == text
            }
            _ => false,
        });
        found
            .unwrap_or_else(|| panic!("no {text} in {:?}", built.items))
            .clone()
    }

    fn tip(&self, text: &str) -> Option<String> {
        let id = self.item(text).id;
        self.built_in("en")
            .tips
            .into_iter()
            .find(|(of, _)| *of == id)
            .map(|(_, tip)| tip)
    }

    /// An item under the "Template" heading, whose rows read like those of the photo.
    fn template_item(&self, text: &str) -> SceneItem {
        let built = self.built_in("en");
        let found = built.items.iter().find(|item| {
            item.id.index >= TEMPLATE_PART
                && matches!(&item.kind, ItemKind::Button { text: found, .. } | ItemKind::Row { text: found } if found == text)
        });
        found
            .unwrap_or_else(|| panic!("no {text} in {:?}", built.items))
            .clone()
    }

    fn action(&self, text: &str) -> Option<panels::PanelAction> {
        self.click(self.item(text).id.index)
    }

    fn template_action(&self, text: &str) -> Option<panels::PanelAction> {
        self.click(self.template_item(text).id.index)
    }

    fn click(&self, index: u32) -> Option<panels::PanelAction> {
        let outcome = Outcome::Click {
            id: WidgetId {
                owner: PanelKind::PhotoInfo.owner(),
                index,
            },
            at: PointD::default(),
            ctrl: false,
            shift: false,
        };
        panels::action(&outcome, None, &PanelSnapshot::PhotoInfo(self.snapshot()))
    }

    /// A click on the row `text`, the box answered with `typed`.
    fn type_into(&mut self, text: &str, typed: Option<&str>) {
        *lock(&self.env.dialog.text_answer) = typed.map(str::to_owned);
        let action = self.action(text).expect("the item does something");
        panels::apply(&mut self.env.vm, &action);
        self.refresh();
    }

    /// A click on an item of the template part, a box answered with `typed`.
    fn click_template(&mut self, text: &str, typed: Option<&str>) {
        *lock(&self.env.dialog.text_answer) = typed.map(str::to_owned);
        let action = self.template_action(text).expect("the item does something");
        panels::apply(&mut self.env.vm, &action);
        self.refresh();
    }

    fn prompts(&self) -> Vec<(String, String)> {
        lock(&self.env.dialog.text_prompts).clone()
    }

    fn confirmations(&self) -> usize {
        lock(&self.env.dialog.confirmations).len()
    }

    fn reads(&self) -> u64 {
        self.env.vm.panel_states().photo_info.reads()
    }
}

/// The first item index of the template part.
const TEMPLATE_PART: u32 = 20;

/// The stored switches and template.
#[derive(Default)]
struct Store {
    template: Mutex<MetadataTemplate>,
    saves: Mutex<Vec<MetadataTemplate>>,
    fails: AtomicBool,
}

impl RatingStore for Store {
    fn load_enabled(&self) -> bool {
        true
    }

    fn save_enabled(&self, _enabled: bool) -> io::Result<()> {
        Ok(())
    }

    fn load_template(&self) -> MetadataTemplate {
        lock(&self.template).clone()
    }

    fn save_template(&self, changes: &[(TextField, Vec<String>)]) -> io::Result<()> {
        if self.fails.load(Ordering::SeqCst) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let mut template = lock(&self.template);
        for (field, values) in changes {
            template.set(*field, values.clone());
        }
        lock(&self.saves).push(template.clone());
        Ok(())
    }
}

fn ann() -> MetadataTemplate {
    MetadataTemplate {
        creator: owned(&["Ann"]),
        copyright: "(c) Ann".to_owned(),
        usage_terms: String::new(),
    }
}

/// `count` photos opened with `store` connected.
fn with_store(count: usize, store: Arc<Store>, setup: impl FnOnce(&Disk)) -> Rig {
    let mut rig = Rig::unopened(count, true, setup);
    rig.env.vm.set_rating_store(store);
    rig.env.settle();
    rig.open();
    rig
}

fn holding(template: MetadataTemplate) -> Arc<Store> {
    Arc::new(Store {
        template: Mutex::new(template),
        ..Store::default()
    })
}

const UNSET: [&str; 7] = [
    "Title: —",
    "Caption: —",
    "Creator: —",
    "Copyright: —",
    "Usage terms: —",
    "City: —",
    "Country: —",
];

#[test]
fn the_rows_show_the_known_values_in_order_with_the_whole_value_in_the_tip() {
    let rig = Rig::new(1, |disk| {
        disk.set("0.jpg", TextField::Title, &["Sea"]);
        disk.set("0.jpg", TextField::Caption, &["one\r\ntwo"]);
        disk.set("0.jpg", TextField::Creator, &["Ann", "Bo"]);
    });

    let mut expected = owned(&UNSET);
    expected[0] = "Title: Sea".to_owned();
    expected[1] = "Caption: one two".to_owned();
    expected[2] = "Creator: Ann; Bo".to_owned();
    assert_eq!(rig.texts(), expected);
    assert!(expected.iter().all(|text| rig.item(text).enabled));
    assert_eq!(rig.tip("Caption: one two").as_deref(), Some("one\r\ntwo"));
    assert_eq!(rig.tip("City: —"), None);
}

#[test]
fn a_photo_without_a_sidecar_unlocks_after_its_first_read_and_asks_for_a_repaint() {
    let mut rig = Rig::unopened(1, true, |_| {});
    rig.open_unread();
    assert_eq!(rig.texts(), UNSET);
    assert!(!rig.item("Title: —").enabled);
    assert_eq!(rig.action("Title: —"), None);
    let before = rig.revision();

    let changes = rig.env.settle();

    assert!(changes.workspace);
    assert!(rig.revision() > before);
    assert!(rig.item("Title: —").enabled);
}

#[test]
fn a_read_that_gave_nothing_says_so_instead_of_locked_rows() {
    let mut rig = Rig::unopened(1, true, |disk| {
        lock(&disk.locked).insert("0.jpg".to_owned());
    });
    rig.open_unread();
    let before = rig.revision();

    let changes = rig.env.settle();

    assert!(changes.workspace);
    assert!(rig.revision() > before);
    assert_eq!(rig.texts(), [photo_info_texts::not_read("en")]);
}

#[test]
fn a_refused_field_cannot_be_clicked() {
    let rig = Rig::new(1, |disk| {
        lock(&disk.texts).entry("0.jpg".to_owned()).or_default().refused = 1 << TextField::City.index();
    });

    let text = "City: cannot be read here";
    assert!(!rig.item(text).enabled);
    assert_eq!(rig.action(text), None);
    assert!(rig.item("Country: —").enabled);
}

#[test]
fn an_empty_ok_removes_the_field() {
    let mut rig = Rig::new(1, |disk| disk.set("0.jpg", TextField::Title, &["Sea"]));

    rig.type_into("Title: Sea", Some(""));

    assert_eq!(rig.prompts(), [("Title".to_owned(), "Sea".to_owned())]);
    assert_eq!(rig.disk.writes(), [one_field("0.jpg", TextField::Title, &[])]);
    assert_eq!(rig.texts(), UNSET);
}

#[test]
fn a_held_back_change_leaves_the_shown_values_on_screen() {
    let mut rig = Rig::new(1, |disk| disk.set("0.jpg", TextField::Title, &["Sea"]));
    let edit = TextEdit {
        set: vec![(TextField::Title, owned(&["AI"]))],
        only_if: vec![(TextField::Title, Vec::new())],
    };

    rig.env.vm.apply_metadata(XmpChange::Text(edit), false);
    rig.refresh();

    assert_eq!(rig.disk.writes().len(), 1);
    assert_eq!(rig.texts()[0], "Title: Sea");
}

#[test]
fn cancel_and_an_unchanged_text_write_nothing() {
    let mut rig = Rig::new(1, |disk| {
        disk.set("0.jpg", TextField::Caption, &["one\ntwo"]);
        disk.set("0.jpg", TextField::Creator, &["Ann", "Bo"]);
    });

    rig.type_into("Caption: one two", None);
    rig.type_into("Caption: one two", Some("one two"));
    rig.type_into("Creator: Ann; Bo", Some("Ann; Bo"));
    rig.type_into("Creator: Ann; Bo", Some("Ann ;Bo;"));
    rig.type_into("Title: —", Some(""));

    assert_eq!(rig.prompts().len(), 5);
    assert_eq!(rig.prompts()[0].1, "one two");
    assert!(rig.disk.writes().is_empty());
}

#[test]
fn exactly_the_field_typed_is_written() {
    let mut rig = Rig::new(1, |disk| disk.set("0.jpg", TextField::Title, &["Sea"]));

    rig.type_into("Creator: —", Some("Ann; Bo ; "));

    assert_eq!(
        rig.disk.writes(),
        [one_field("0.jpg", TextField::Creator, &["Ann", "Bo"])]
    );
    assert_eq!(rig.texts()[0], "Title: Sea");
    assert_eq!(rig.texts()[2], "Creator: Ann; Bo");
}

#[test]
fn a_text_that_is_too_long_is_told_and_not_written() {
    let mut rig = Rig::new(1, |_| {});

    rig.type_into("City: —", Some(&"a".repeat(65)));

    assert_eq!(
        rig.env.vm.status_text(),
        photo_info_texts::refused("en", &TextError::TooLong)
    );
    assert!(rig.disk.writes().is_empty());
}

#[test]
fn a_selection_asks_once_and_one_undo_takes_it_back() {
    let mut rig = Rig::new(3, |_| {});
    rig.env.vm.select_all_shown();
    rig.refresh();
    let mut expected: Vec<String> = TextField::ALL
        .into_iter()
        .map(|field| photo_info_texts::field_label("en", field))
        .collect();
    expected.push(photo_info_texts::selection_note("en", 3));
    // The note is wrapped into rows.
    assert_eq!(rig.texts().join(" "), expected.join(" "));

    rig.type_into("Title", Some(""));
    assert_eq!(rig.confirmations(), 0);

    rig.type_into("Title", Some("Trip"));
    assert_eq!(rig.confirmations(), 1);
    assert_eq!(rig.disk.writes().len(), 3);
    assert_eq!(rig.prompts()[1], ("Title".to_owned(), String::new()));

    rig.env.vm.undo();
    rig.refresh();

    assert_eq!(rig.confirmations(), 2);
    for at in 0..3 {
        assert!(
            rig.disk.values(&format!("{at}.jpg"), TextField::Title).is_empty(),
            "{at}"
        );
    }
}

#[test]
fn nothing_is_written_when_the_photo_or_the_value_changed_under_the_box() {
    let not_run = feature_texts::english(FeatureText::ActionNotRun);
    let mut rig = Rig::new(2, |_| {});
    let target = rig.env.vm.photo_info_target().expect("a photo");

    let (_, asked) = rig.env.vm.begin_photo_text_prompt(&target, TextField::Title);
    let asked = asked.expect("a box");
    rig.env.vm.next();
    rig.refresh();
    rig.env.vm.finish_photo_text_prompt(&asked, Some("x"));
    assert_eq!(rig.env.vm.status_text(), not_run);
    // A click of the panel of the photo before opens no box.
    rig.env.vm.prompt_photo_text(&target, TextField::Title);
    assert!(rig.prompts().is_empty());
    assert!(rig.disk.writes().is_empty());

    rig.env.vm.set_status_text("");
    let target = rig.env.vm.photo_info_target().expect("a photo");
    let (_, asked) = rig.env.vm.begin_photo_text_prompt(&target, TextField::Title);
    let asked = asked.expect("a box");
    let other = TextEdit {
        set: vec![(TextField::Title, owned(&["other"]))],
        only_if: Vec::new(),
    };
    rig.env.vm.apply_metadata(XmpChange::Text(other), false);
    rig.refresh();
    rig.env.vm.finish_photo_text_prompt(&asked, Some("x"));
    assert_eq!(rig.env.vm.status_text(), not_run);
    assert_eq!(rig.disk.values("1.jpg", TextField::Title), ["other"]);
}

#[test]
fn with_ratings_off_the_panel_offers_to_turn_them_on() {
    let mut rig = Rig::unopened(1, false, |_| {});
    rig.open();
    assert_eq!(rig.texts(), ["Turn on ratings"]);
    for (language, title) in [("en", "Info"), ("vi", "Thông tin")] {
        let header = rig.built_in(language).items.remove(0);
        assert!(matches!(header.kind, ItemKind::Header { text, .. } if text == title));
    }

    let action = rig.action("Turn on ratings").expect("button");
    panels::apply(&mut rig.env.vm, &action);
    rig.refresh();

    assert!(rig.env.vm.rating_enabled());
    assert_eq!(rig.texts(), UNSET);
}

#[test]
fn without_a_writer_there_is_no_panel() {
    let mut env = MainEnv::new();
    let (folder, _) = env.images("album", &["0.jpg"]);
    env.open(&folder);

    let snapshot = panels::read(PanelKind::PhotoInfo, &env.vm, &ShellSnapshot::default());

    assert_eq!(snapshot, PanelSnapshot::PhotoInfo(photo_info::Snapshot::Absent));
}

#[test]
fn values_inside_a_jpeg_are_read_once_and_shown_read_only() {
    let mut rig = Rig::unopened(2, true, |disk| {
        disk.set("0.jpg", TextField::Country, &["Laos"]);
        // The sidecar wins over the value inside the JPEG.
        disk.set("0.jpg", TextField::City, &["Pakse"]);
    });
    for name in ["0.jpg", "1.jpg"] {
        std::fs::write(std::path::Path::new(&rig.folder).join(name), jpeg_with_xmp(EMBEDDED)).expect("jpeg");
    }
    rig.open();
    rig.refresh();

    assert_eq!(rig.reads(), 1);
    let title = "Title (in the file): Inside";
    assert!(!rig.item(title).enabled);
    assert_eq!(rig.action(title), None);
    assert!(rig.item("City: Pakse").enabled);
    assert!(rig.item("Country: Laos").enabled);
    assert!(rig.item("Caption: —").enabled);
    assert!(rig.says(&photo_info_texts::turn_on_jpeg_writing("en")));
    let target = rig.env.vm.photo_info_target().expect("a photo");
    assert_eq!(rig.env.vm.begin_photo_text_prompt(&target, TextField::Title).1, None);

    rig.env.vm.next();
    rig.refresh();
    assert_eq!(rig.reads(), 2);

    rig.env.vm.set_jpeg_xmp(true);
    rig.refresh();
    assert_eq!(rig.reads(), 2);
    assert_eq!(rig.texts(), UNSET);
}

#[test]
fn a_hidden_panel_reads_no_jpeg() {
    let mut rig = Rig::unopened(1, true, |_| {});
    std::fs::write(std::path::Path::new(&rig.folder).join("0.jpg"), jpeg_with_xmp(EMBEDDED)).expect("jpeg");
    rig.visible.clear();

    rig.open();

    assert_eq!(rig.reads(), 0);
    assert_eq!(rig.texts(), UNSET);
    let target = rig.env.vm.photo_info_target().expect("a photo");
    assert_eq!(
        rig.env.vm.photo_info_read(target.photo.as_deref().expect("one")),
        PhotoInfoRead::Known
    );
}

#[test]
fn a_jpeg_without_a_raw_has_locked_rows_while_jpeg_writing_is_off() {
    let mut rig = Rig::unopened(1, true, |_| {});
    std::fs::remove_file(std::path::Path::new(&rig.folder).join("0.arw")).expect("remove the RAW");
    rig.open();

    assert_eq!(rig.texts()[..7], UNSET);
    assert!(UNSET.iter().all(|text| !rig.item(text).enabled));
    assert_eq!(rig.action("Title: —"), None);
    assert!(rig.says(&photo_info_texts::turn_on_jpeg_writing("en")));
    let target = rig.env.vm.photo_info_target().expect("a photo");
    assert_eq!(rig.env.vm.begin_photo_text_prompt(&target, TextField::Title).1, None);

    rig.env.vm.set_jpeg_xmp(true);
    rig.refresh();

    assert_eq!(rig.texts(), UNSET);
    assert!(rig.item("Title: —").enabled);
}

#[test]
fn a_format_that_is_never_written_has_locked_rows_and_no_note() {
    let mut rig = Rig::unopened(0, true, |_| {});
    rig.env.add_image(&rig.folder, "0.png");
    rig.open();

    for jpeg_writing in [false, true] {
        rig.env.vm.set_jpeg_xmp(jpeg_writing);
        rig.refresh();

        assert_eq!(rig.texts(), UNSET, "{jpeg_writing}");
        assert!(UNSET.iter().all(|text| !rig.item(text).enabled), "{jpeg_writing}");
        assert_eq!(rig.action("Title: —"), None, "{jpeg_writing}");
        let target = rig.env.vm.photo_info_target().expect("a photo");
        assert_eq!(rig.env.vm.begin_photo_text_prompt(&target, TextField::Title).1, None);
    }
    assert_eq!(rig.reads(), 0);
}

#[test]
fn a_long_value_is_cut_at_its_end_and_keeps_the_name_and_the_mark_in_front() {
    let long = "w".repeat(2000);
    let mut rig = Rig::unopened(1, true, |disk| {
        for field in TextField::ALL.into_iter().skip(1) {
            disk.set("0.jpg", field, &[&long]);
        }
    });
    let title = format!(r#"<dc:title><rdf:Alt><rdf:li xml:lang="x-default">{long}</rdf:li></rdf:Alt></dc:title>"#);
    std::fs::write(std::path::Path::new(&rig.folder).join("0.jpg"), jpeg_with_xmp(&title)).expect("jpeg");
    rig.open();

    for language in ["en", "vi"] {
        let built = rig.built_in(language);
        // Only a left-aligned row is cut at its end, so what leads the text stays visible.
        let texts: Vec<&str> = built
            .items
            .iter()
            .filter(|item| item.id.index < TEMPLATE_PART)
            .filter_map(|item| match &item.kind {
                ItemKind::Row { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 7, "{language}");
        for (field, text) in TextField::ALL.into_iter().zip(texts) {
            let mut name = photo_info_texts::field_label(language, field);
            if field == TextField::Title {
                name = format!("{name} ({})", photo_info_texts::in_the_file(language));
            }
            assert!(text.starts_with(&format!("{name}: w")), "{language}: {text}");
        }
        assert!(built.tips.iter().any(|(_, tip)| *tip == long), "{language}");
    }
}

#[test]
fn the_template_is_loaded_on_a_worker_and_its_rows_change_and_save_it() {
    let store = holding(ann());
    let mut rig = Rig::unopened(1, true, |_| {});
    rig.env.vm.set_rating_store(store.clone());
    assert!(rig.env.vm.metadata_template().is_empty(), "not read on the UI thread");
    rig.env.settle();
    rig.open();
    assert_eq!(rig.env.vm.metadata_template(), &ann());
    assert_eq!(
        rig.texts_where(|index| index >= TEMPLATE_PART),
        [
            "Template",
            "Creator: Ann",
            "Copyright: (c) Ann",
            "Usage terms: —",
            "Apply to this photo"
        ]
    );

    rig.click_template("Creator: Ann", Some("Ann"));
    rig.click_template("Creator: Ann", None);
    assert!(lock(&store.saves).is_empty());

    rig.click_template("Usage terms: —", Some(" Ask first "));
    rig.click_template("Copyright: (c) Ann", Some(""));

    let expected = MetadataTemplate {
        creator: owned(&["Ann"]),
        copyright: String::new(),
        usage_terms: "Ask first".to_owned(),
    };
    assert_eq!(rig.env.vm.metadata_template(), &expected);
    assert_eq!(lock(&store.saves).last(), Some(&expected));
    assert_eq!(
        rig.prompts().last().map(|(_, initial)| initial.as_str()),
        Some("(c) Ann")
    );
    assert!(
        rig.disk.writes().is_empty(),
        "no photo is changed by editing the template"
    );
}

#[test]
fn an_empty_template_disables_the_button_and_applies_nothing() {
    let mut rig = with_store(1, holding(MetadataTemplate::default()), |_| {});

    assert!(!rig.template_item("Apply to this photo").enabled);
    assert_eq!(rig.template_action("Apply to this photo"), None);
    assert!(!rig.env.vm.has_metadata_template());
    rig.env.vm.apply_template();
    rig.refresh();
    assert!(rig.disk.writes().is_empty());
}

#[test]
fn the_button_writes_only_the_fields_of_the_template_and_one_undo_takes_them_back() {
    let mut rig = with_store(1, holding(ann()), |disk| {
        disk.set("0.jpg", TextField::Title, &["Sea"]);
        disk.set("0.jpg", TextField::Creator, &["Old"]);
    });
    assert!(rig.env.vm.has_metadata_template());

    rig.click_template("Apply to this photo", None);

    let edit = TextEdit {
        set: vec![
            (TextField::Creator, owned(&["Ann"])),
            (TextField::Copyright, owned(&["(c) Ann"])),
        ],
        only_if: Vec::new(),
    };
    assert_eq!(rig.disk.writes(), [("0.jpg".to_owned(), edit)]);
    assert_eq!(rig.confirmations(), 0);
    assert_eq!(rig.texts()[..1], ["Title: Sea"]);

    rig.env.vm.undo();
    rig.refresh();

    assert_eq!(rig.disk.values("0.jpg", TextField::Creator), ["Old"]);
    assert!(rig.disk.values("0.jpg", TextField::Copyright).is_empty());
    assert_eq!(rig.disk.values("0.jpg", TextField::Title), ["Sea"]);
}

#[test]
fn a_selection_is_asked_once_and_one_undo_restores_each_photo() {
    let mut rig = with_store(3, holding(ann()), |disk| {
        disk.set("0.jpg", TextField::Creator, &["Old"]);
        disk.set("1.jpg", TextField::Creator, &["Ann"]);
        disk.set("1.jpg", TextField::Copyright, &["(c) Ann"]);
    });
    rig.env.vm.select_all_shown();
    rig.refresh();

    rig.click_template("Apply to 3 photos", None);

    assert_eq!(rig.confirmations(), 1);
    for at in 0..3 {
        let name = format!("{at}.jpg");
        assert_eq!(rig.disk.values(&name, TextField::Creator), ["Ann"], "{at}");
        assert_eq!(rig.disk.values(&name, TextField::Copyright), ["(c) Ann"], "{at}");
    }

    rig.env.vm.undo();
    rig.refresh();

    assert_eq!(rig.disk.values("0.jpg", TextField::Creator), ["Old"]);
    assert!(rig.disk.values("0.jpg", TextField::Copyright).is_empty());
    // It held the values already.
    assert_eq!(rig.disk.values("1.jpg", TextField::Creator), ["Ann"]);
    assert_eq!(rig.disk.values("1.jpg", TextField::Copyright), ["(c) Ann"]);
    assert!(rig.disk.values("2.jpg", TextField::Creator).is_empty());
    assert!(rig.disk.values("2.jpg", TextField::Copyright).is_empty());
}

#[test]
fn a_photo_with_a_raw_beside_it_gets_the_jpeg_only_with_the_switch_on() {
    let mut rig = with_store(1, holding(ann()), |_| {});

    rig.env.vm.apply_template();
    rig.refresh();
    assert_eq!(rig.disk.writes().len(), 1);
    assert!(lock(&rig.disk.jpegs).is_empty());

    rig.env.vm.set_jpeg_xmp(true);
    rig.refresh();
    rig.env.vm.apply_template();
    rig.refresh();

    assert_eq!(rig.disk.writes().len(), 2);
    assert_eq!(*lock(&rig.disk.jpegs), ["0.jpg"]);
}

#[test]
fn a_click_on_a_panel_of_another_photo_applies_nothing() {
    let mut rig = with_store(2, holding(ann()), |_| {});
    let action = rig.template_action("Apply to this photo").expect("button");
    rig.env.vm.next();
    rig.refresh();

    panels::apply(&mut rig.env.vm, &action);
    rig.refresh();

    assert!(rig.disk.writes().is_empty());
}

#[test]
fn a_close_waits_for_the_save_of_the_template() {
    let store = holding(MetadataTemplate::default());
    let mut rig = with_store(1, store.clone(), |_| {});
    *lock(&rig.env.dialog.text_answer) = Some("Ann".to_owned());
    rig.env.vm.prompt_template_text(TextField::Creator);
    assert!(rig.env.vm.defer_close_for_file_action());
    let closed = Arc::new(Mutex::new(false));
    let seen = Arc::clone(&closed);
    rig.env.vm.when_file_action_idle(Box::new(move || *lock(&seen) = true));

    rig.env
        .settle_holding("everything but the save", &["rating-switch"], |_| false);
    assert!(!*lock(&closed));
    assert!(lock(&store.saves).is_empty());

    rig.env.settle();
    assert!(*lock(&closed));
    assert_eq!(lock(&store.saves).len(), 1);
}

#[test]
fn a_failed_save_is_told_and_the_template_stays_for_the_session() {
    let store = Arc::new(Store {
        fails: AtomicBool::new(true),
        ..Store::default()
    });
    let mut rig = with_store(1, store.clone(), |_| {});

    rig.click_template("Creator: —", Some("Ann"));

    assert!(rig.env.vm.status_text().starts_with("The template was not saved: "));
    assert_eq!(rig.env.vm.metadata_template().creator, ["Ann"]);
    assert!(rig.template_item("Apply to this photo").enabled);

    // The next save writes what the failed one did not.
    store.fails.store(false, Ordering::SeqCst);
    rig.click_template("Copyright: —", Some("(c)"));

    let stored = lock(&store.template).clone();
    assert_eq!((stored.creator, stored.copyright.as_str()), (owned(&["Ann"]), "(c)"));
}

#[test]
fn a_save_writes_only_the_changed_field_over_what_the_file_holds_by_then() {
    let store = holding(MetadataTemplate::default());
    let mut rig = with_store(1, store.clone(), |_| {});
    // Another window, or a file that could not be read at startup.
    *lock(&store.template) = ann();

    rig.click_template("Usage terms: —", Some("Ask first"));

    let expected = MetadataTemplate {
        usage_terms: "Ask first".to_owned(),
        ..ann()
    };
    assert_eq!(*lock(&store.template), expected);
}

struct DefaultShow;

impl SlideshowStore for DefaultShow {
    fn load(&self) -> SlideshowSettings {
        SlideshowSettings::default()
    }

    fn save(&self, _value: &SlideshowSettings) -> io::Result<()> {
        Ok(())
    }
}

/// No photo is ever left.
struct StoppedTimer;

impl SlideTimer for StoppedTimer {
    fn start(&self, _time: std::time::Duration, _fire: Box<dyn FnOnce() + Send>) -> Box<dyn Send> {
        Box::new(())
    }
}

/// A show that the user then took out of full screen, where the panel can be clicked.
fn start_show(rig: &mut Rig) {
    rig.env.vm.set_slideshow_timer(Arc::new(StoppedTimer));
    rig.env.vm.set_slideshow_store(Arc::new(DefaultShow));
    rig.env.settle();
    rig.env.vm.apply_feature("Feature.Slideshow.Start");
    rig.env.vm.toggle_fullscreen();
    rig.refresh();
    assert!(show_runs(rig));
}

fn show_runs(rig: &Rig) -> bool {
    rig.env.vm.feature_keys().contains(FeatureKey::SlideStop)
}

#[test]
fn the_boxes_of_the_info_panel_end_a_slideshow() {
    let mut rig = with_store(1, holding(MetadataTemplate::default()), |_| {});

    start_show(&mut rig);
    let target = rig.env.vm.photo_info_target().expect("a photo");
    rig.env.vm.prompt_photo_text(&target, TextField::Title);
    assert!(!show_runs(&rig));
    assert!(rig.env.vm.settings().show_info_overlay);

    start_show(&mut rig);
    rig.env.vm.prompt_template_text(TextField::Creator);
    assert!(!show_runs(&rig));
    assert!(rig.env.vm.settings().show_info_overlay);
    assert_eq!(rig.prompts().len(), 2);
}
