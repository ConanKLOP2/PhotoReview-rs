//! The tools that write marks, keywords and collection members, over real files under a `TempRoot`.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use pr_app::coordinators::metadata::{MetadataWriter, SettingsMetadataWriter};
use pr_core::abstractions::{AppendStream, FileReplacer, FileStat, FileSystem, ReadSeek, SystemClock};
use pr_core::app_paths::AppPaths;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::assistant_log::{AssistantLog, Entry, EntryState, MAX_ENTRIES, PhotoState};
use pr_core::library::collections::CollectionStore;
use pr_core::metadata::{
    Flag, KeywordEdit, Label, LabelNames, Rating, TextEdit, TextField, XmpChange, XmpMetadata, patch_jpeg, read,
};
use pr_core::settings::app_settings::EnglishSettingsTexts;
use pr_core::time::DateTimeUtc;
use pr_mcp::tools::specs;
use pr_mcp::{Server, Services};
use pr_test_support::TempRoot;
use serde_json::{Value, json};

use crate::common::{Unused, call, check_schema, send, xmp};

/// Held by every swap, so that the two steps of one never mix with those of another.
static SWAP: Mutex<()> = Mutex::new(());

/// `ReplaceFileW` in miniature; the target is there at every moment of a swap that works.
#[derive(Default)]
struct Replacer {
    /// The swap stops after the target was moved away.
    fail: AtomicBool,
    /// Removed right after the next swap, as if renamed by another program.
    vanish: Mutex<Option<PathBuf>>,
    /// A folder whose JSON files are read at every swap, into `seen`.
    watched: Mutex<Option<PathBuf>>,
    seen: Mutex<Vec<Vec<Value>>>,
}

impl FileReplacer for Replacer {
    fn is_read_only(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().readonly())
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        let _one = SWAP.lock().unwrap_or_else(PoisonError::into_inner);
        if self.fail.load(Ordering::SeqCst) {
            std::fs::rename(target, displaced)?;
            return Err(io::Error::other("SECRET"));
        }
        if let Some(folder) = self.watched.lock().expect("watched").as_ref() {
            let mut files = Vec::new();
            for file in std::fs::read_dir(folder)? {
                let path = file?.path();
                if path.extension().is_some_and(|extension| extension == "json") {
                    files.push(serde_json::from_slice(&std::fs::read(path)?)?);
                }
            }
            self.seen.lock().expect("seen").push(files);
        }
        std::fs::copy(target, displaced)?;
        std::fs::rename(replacement, target)?;
        if let Some(photo) = self.vanish.lock().expect("vanish").take() {
            std::fs::remove_file(photo)?;
        }
        Ok(())
    }
}

/// The real file system, which can claim that a file of one name is a link to a place outside.
#[derive(Default)]
struct Files {
    linked_out: Mutex<Option<&'static str>>,
    /// A file a swap moved away cannot be moved back.
    stuck: AtomicBool,
    /// How many writes into the log of changes work before every later one fails.
    log_writes: Mutex<Option<usize>>,
}

impl FileSystem for Files {
    fn file_exists(&self, path: &Path) -> bool {
        PhysicalFileSystem.file_exists(path)
    }
    fn get_stored_file_names(&self, path: &Path) -> io::Result<Vec<String>> {
        PhysicalFileSystem.get_stored_file_names(path)
    }
    fn directory_exists(&self, path: &Path) -> bool {
        PhysicalFileSystem.directory_exists(path)
    }
    fn get_file_stat(&self, path: &Path) -> Option<FileStat> {
        PhysicalFileSystem.get_file_stat(path)
    }
    fn move_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        if self.stuck.load(Ordering::SeqCst) && source.extension().is_some_and(|extension| extension == "old") {
            return Err(io::Error::other("SECRET"));
        }
        PhysicalFileSystem.move_file(source, destination)
    }
    fn copy_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        PhysicalFileSystem.copy_file(source, destination)
    }
    fn delete(&self, path: &Path) -> io::Result<()> {
        PhysicalFileSystem.delete(path)
    }
    fn open_read_shared(&self, path: &Path, buffer_size: usize) -> io::Result<Box<dyn ReadSeek>> {
        PhysicalFileSystem.open_read_shared(path, buffer_size)
    }
    fn open_append(&self, path: &Path, durable: bool) -> io::Result<Box<dyn AppendStream>> {
        PhysicalFileSystem.open_append(path, durable)
    }
    fn write_all_text_atomic(&self, path: &Path, text: &str, durable: bool) -> io::Result<()> {
        if path
            .parent()
            .is_some_and(|folder| folder.ends_with("assistant-changes"))
        {
            let mut left = self.log_writes.lock().expect("log");
            if let Some(left) = left.as_mut() {
                if *left == 0 {
                    return Err(io::Error::other("SECRET"));
                }
                *left -= 1;
            }
        }
        PhysicalFileSystem.write_all_text_atomic(path, text, durable)
    }
    fn read_all_text(&self, path: &Path) -> io::Result<String> {
        PhysicalFileSystem.read_all_text(path)
    }
    fn enumerate_files(&self, directory: &Path, pattern: &str) -> io::Result<Vec<PathBuf>> {
        PhysicalFileSystem.enumerate_files(directory, pattern)
    }
    fn enumerate_directories(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        PhysicalFileSystem.enumerate_directories(directory)
    }
    fn create_directory(&self, path: &Path) -> io::Result<()> {
        PhysicalFileSystem.create_directory(path)
    }
    fn resolve_real_path(&self, path: &Path) -> io::Result<PathBuf> {
        let linked = *self.linked_out.lock().expect("linked");
        if linked.is_some_and(|name| path.file_name().is_some_and(|own| own == name)) {
            return Ok(PathBuf::from(r"Z:\elsewhere\target.xmp"));
        }
        PhysicalFileSystem.resolve_real_path(path)
    }
}

struct Fixture {
    root: TempRoot,
    paths: AppPaths,
    files: Arc<Files>,
    replacer: Arc<Replacer>,
    /// The bytes every photo was made with.
    photos_made: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    /// The server runs inside an app package.
    packaged: bool,
}

impl Fixture {
    /// Access, changes and ratings on for the folder `Photos`.
    fn new(label: &str) -> Self {
        let root = TempRoot::new(label);
        let paths = AppPaths::new(&root.join("local"), None, false);
        let fixture = Self {
            paths,
            files: Arc::default(),
            replacer: Arc::default(),
            photos_made: Mutex::default(),
            packaged: false,
            root,
        };
        std::fs::create_dir_all(fixture.photos()).expect("folder");
        fixture.access(true, true);
        fixture.ratings(true, false);
        fixture
    }

    fn photos(&self) -> PathBuf {
        self.root.join("Photos")
    }

    fn path(&self, name: &str) -> String {
        self.photos().join(name).to_string_lossy().into_owned()
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(path, bytes).expect("write");
    }

    fn photo_holding(&self, name: &str, bytes: &[u8]) {
        let path = self.photos().join(name);
        Self::write(&path, bytes);
        self.photos_made.lock().expect("made").insert(path, bytes.to_vec());
    }

    fn photo(&self, name: &str) {
        self.photo_holding(name, format!("not really a photo: {name}").as_bytes());
    }

    /// A RAW with a sidecar.
    fn rated(&self, base: &str, attributes: &str, keywords: &[&str]) {
        self.photo(&format!("{base}.cr3"));
        Self::write(&self.sidecar(base), xmp(attributes, keywords).as_bytes());
    }

    fn sidecar(&self, base: &str) -> PathBuf {
        self.photos().join(format!("{base}.xmp"))
    }

    fn values(&self, base: &str) -> XmpMetadata {
        let bytes = std::fs::read(self.sidecar(base)).expect("sidecar");
        read(&bytes, &LabelNames::default()).expect("a whole document")
    }

    fn words(&self, base: &str) -> Vec<String> {
        self.values(base).keywords.to_vec()
    }

    fn assert_photos_untouched(&self) {
        for (path, bytes) in self.photos_made.lock().expect("made").iter() {
            assert_eq!(&std::fs::read(path).expect("photo"), bytes, "{}", path.display());
        }
    }

    fn access(&self, enabled: bool, writes: bool) {
        let text = json!({"version": 1, "enabled": enabled, "allowPictures": false, "allowWrites": writes,
            "folders": [self.photos().to_string_lossy()]});
        Self::write(&self.paths.mcp_settings_file(), text.to_string().as_bytes());
    }

    /// Access on for the folder, with changes and titles and captions as said.
    fn texts(&self, writes: bool, texts: bool) {
        let text = json!({"version": 1, "enabled": true, "allowWrites": writes, "allowTexts": texts,
            "folders": [self.photos().to_string_lossy()]});
        Self::write(&self.paths.mcp_settings_file(), text.to_string().as_bytes());
    }

    fn text(&self, base: &str, field: TextField) -> Vec<String> {
        self.values(base)
            .text
            .map_or_else(Vec::new, |text| text.get(field).to_vec())
    }

    fn ratings(&self, enabled: bool, jpeg: bool) {
        let text = json!({"version": 1, "ratingEnabled": enabled, "jpegXmp": jpeg});
        Self::write(&self.paths.metadata_settings_file(), text.to_string().as_bytes());
    }

    fn collections(&self, collections: &Value) {
        let text = json!({"version": 1, "collections": collections});
        Self::write(&self.paths.collections_file(), text.to_string().as_bytes());
    }

    fn store(&self) -> CollectionStore {
        CollectionStore::new(self.files.clone(), self.paths.collections_file())
    }

    /// The file names of the members of the collection `name`, sorted.
    fn members(&self, name: &str) -> Vec<String> {
        let collections = self.store().load().expect("collections");
        let found = collections.iter().find(|collection| collection.name == name);
        let mut names: Vec<String> = found
            .expect("the collection")
            .members
            .iter()
            .map(|member| member.rsplit('\\').next().expect("name").to_owned())
            .collect();
        names.sort();
        names
    }

    fn writer(&self) -> SettingsMetadataWriter {
        SettingsMetadataWriter::new(
            self.files.clone(),
            self.replacer.clone(),
            Arc::new(SystemClock),
            self.paths.metadata_settings_file(),
            self.paths.xmp_backup_dir(),
        )
        .with_lock(self.paths.metadata_write_lock_file())
    }

    /// The entries of the log of changes, the newest first.
    fn log(&self) -> Vec<Entry> {
        AssistantLog::new(self.files.clone(), self.paths.assistant_changes_dir())
            .list()
            .expect("log")
            .into_iter()
            .map(|listed| listed.entry.expect("a readable entry"))
            .collect()
    }

    fn server(&self) -> Server {
        let mut server = Server::new(Services {
            file_system: self.files.clone(),
            paths: self.paths.clone(),
            clock: Arc::new(|| Duration::ZERO),
            writer: Arc::new(self.writer()),
            exif: Arc::new(Unused),
            pictures: Arc::new(Unused),
            texts: Arc::new(EnglishSettingsTexts),
            offline: Arc::new(|path: &Path| {
                path.file_name().is_some_and(|name| {
                    let name = name.to_string_lossy();
                    name.starts_with("cloud") || name == "away.jpg"
                })
            }),
            packaged: self.packaged,
        });
        send(
            &mut server,
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}}),
        );
        server
    }
}

/// A JPEG that holds a rating of 4 and the keyword `Sea` inside.
fn marked_jpeg() -> Vec<u8> {
    let segment = |code: u8, payload: &[u8]| {
        let length = u16::try_from(payload.len() + 2).expect("short segment");
        [&[0xFF, code][..], &length.to_be_bytes(), payload].concat()
    };
    let mut jpeg = [
        vec![0xFF, 0xD8],
        segment(0xC0, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]),
        segment(0xDA, &[1, 1, 0, 0, 63, 0]),
        vec![7, 0xFF, 0xD9],
    ]
    .concat();
    for change in [
        XmpChange::Rating(Rating::new(4).expect("stars")),
        XmpChange::Keywords(KeywordEdit::adding(vec!["Sea".to_owned()])),
    ] {
        jpeg = patch_jpeg(&jpeg, &change, &LabelNames::default(), "2030-01-01T00:00:00Z")
            .expect("patch")
            .expect("a change");
    }
    jpeg
}

fn structured(answer: &Value, name: &str) -> Value {
    let reply = answer["result"]["structuredContent"].clone();
    let spec = specs().iter().find(|spec| spec.name == name).expect("spec");
    check_schema(&spec.output_schema, &reply, name);
    reply
}

/// The structured reply of a call that works.
fn ok(server: &mut Server, name: &str, arguments: Value) -> Value {
    let answer = call(server, name, &arguments);
    assert_eq!(answer["result"].get("isError"), None, "{answer}");
    structured(&answer, name)
}

/// The structured reply of a call of which no photo could be tried.
fn untried(server: &mut Server, name: &str, arguments: Value) -> Value {
    let answer = call(server, name, &arguments);
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    structured(&answer, name)
}

/// The error code of a call that is refused as a whole.
fn code(server: &mut Server, name: &str, arguments: Value) -> String {
    let answer = call(server, name, &arguments);
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    let text = answer["result"]["content"][0]["text"].as_str().expect("text");
    let error: Value = serde_json::from_str(text).expect("JSON");
    error["error"]["code"].as_str().expect("code").to_owned()
}

/// The error code of the first change of the first photo.
fn change_code(reply: &Value) -> &str {
    reply["photos"][0]["changes"][0]["error"]["code"]
        .as_str()
        .expect("a failed change")
}

#[test]
fn the_write_tools_are_listed_as_writing() {
    for (name, destructive) in [
        ("set_marks", true),
        ("edit_keywords", true),
        ("add_to_collection", false),
        ("remove_from_collection", true),
        ("set_text", true),
    ] {
        let listing = specs().iter().find(|spec| spec.name == name).expect("spec").listing();
        assert_eq!(listing["annotations"]["readOnlyHint"], false, "{name}");
        assert_eq!(listing["annotations"]["destructiveHint"], destructive, "{name}");
        assert_eq!(listing["annotations"]["idempotentHint"], true, "{name}");
        assert_eq!(
            listing["_meta"],
            json!({"anthropic/requiresUserInteraction": true}),
            "{name}"
        );
    }
}

#[test]
fn every_write_tool_needs_access_and_changes_switched_on() {
    let fixture = Fixture::new("mcp-write-gates");
    fixture.photo("a.cr3");
    let mut server = fixture.server();
    let paths = json!([fixture.path("a.cr3")]);
    let calls = [
        ("set_marks", json!({"paths": paths, "rating": 1})),
        ("edit_keywords", json!({"paths": paths, "add": ["x"]})),
        (
            "add_to_collection",
            json!({"name": "Trip", "paths": paths, "create": true}),
        ),
        ("remove_from_collection", json!({"name": "Trip", "paths": paths})),
        (
            "set_text",
            json!({"photos": [{"path": fixture.path("a.cr3"), "title": "x"}]}),
        ),
    ];
    for (enabled, writes, expected) in [(false, true, "access_off"), (true, false, "writes_off")] {
        fixture.access(enabled, writes);
        for (name, arguments) in &calls {
            assert_eq!(code(&mut server, name, arguments.clone()), expected, "{name}");
        }
    }
    assert!(!fixture.sidecar("a").exists());
    assert!(!fixture.paths.collections_file().exists());
}

#[test]
fn marks_are_replaced_and_the_reply_tells_the_old_and_new_values() {
    let fixture = Fixture::new("mcp-marks");
    fixture.rated("a", "xmp:Rating=\"2\"", &["keep"]);
    let mut server = fixture.server();
    let arguments = json!({"paths": [fixture.path("a.cr3")], "rating": 5, "flag": "pick", "label": "red"});

    let reply = ok(&mut server, "set_marks", arguments.clone());
    assert_eq!(
        reply["photos"][0]["changes"],
        json!([
            {"field": "rating", "ok": true, "previous": 2, "current": 5},
            {"field": "flag", "ok": true, "previous": "none", "current": "pick"},
            {"field": "label", "ok": true, "previous": "none", "current": "red"},
        ])
    );
    assert_eq!(reply["changed"], 1);
    assert_eq!(reply["failed"], 0);
    let values = fixture.values("a");
    assert_eq!(values.rating, Rating::new(5));
    assert_eq!(values.flag, Some(Flag::Picked));
    assert_eq!(values.label, Some(Label::Red));
    assert_eq!(fixture.words("a"), ["keep"]);

    // The same file twice, spelled another way, is one photo, and nothing is left to change.
    let twice = json!([fixture.path("a.cr3"), fixture.path("A.CR3")]);
    let again = ok(&mut server, "set_marks", json!({"paths": twice, "rating": 5}));
    assert_eq!(again["photos"].as_array().expect("photos").len(), 1);
    assert_eq!(
        again["photos"][0]["changes"],
        json!([{"field": "rating", "ok": true, "unchanged": true}])
    );
    assert_eq!(again["changed"], 0);

    let cleared = ok(
        &mut server,
        "set_marks",
        json!({"paths": [fixture.path("a.cr3")], "rating": 0}),
    );
    assert_eq!(cleared["photos"][0]["changes"][0]["previous"], 5);
    assert_eq!(cleared["photos"][0]["changes"][0]["current"], 0);
    fixture.assert_photos_untouched();
}

#[test]
fn arguments_that_do_not_fit_are_refused() {
    let fixture = Fixture::new("mcp-write-arguments");
    fixture.photo("a.cr3");
    let mut server = fixture.server();
    let paths = json!([fixture.path("a.cr3")]);

    for arguments in [json!({"paths": paths}), json!({"paths": paths, "rating": null})] {
        let answer = call(&mut server, "set_marks", &arguments);
        assert_eq!(answer["error"]["code"], -32602, "{arguments}");
    }
    let many = json!(vec![fixture.path("a.cr3"); 51]);
    for (name, arguments) in [
        ("set_marks", json!({"paths": many, "rating": 1})),
        ("set_marks", json!({"paths": [], "rating": 1})),
        ("set_marks", json!({"paths": paths, "rating": 6})),
        ("set_marks", json!({"paths": paths, "flag": "maybe"})),
        ("set_marks", json!({"paths": paths, "rating": 1, "other": 1})),
        ("edit_keywords", json!({"paths": many, "add": ["x"]})),
        (
            "add_to_collection",
            json!({"name": "Trip", "paths": many, "create": true}),
        ),
        (
            "add_to_collection",
            json!({"name": " ", "paths": paths, "create": true}),
        ),
        (
            "add_to_collection",
            json!({"name": "a\u{202E}b", "paths": paths, "create": true}),
        ),
        (
            "add_to_collection",
            json!({"name": "n".repeat(201), "paths": paths, "create": true}),
        ),
        ("remove_from_collection", json!({"name": "Trip", "paths": []})),
    ] {
        assert_eq!(code(&mut server, name, arguments), "bad_arguments", "{name}");
    }
    assert!(!fixture.sidecar("a").exists());
}

#[test]
fn hostile_keywords_are_refused_and_nothing_is_written() {
    let fixture = Fixture::new("mcp-write-hostile");
    fixture.photo("a.cr3");
    let mut server = fixture.server();
    let paths = json!([fixture.path("a.cr3")]);
    let long = "k".repeat(65);
    for word in ["a,b", "a;b", "a|b", "x\u{202E}y", "a\nb", "", "   ", " padded", &long] {
        let arguments = json!({"paths": paths, "add": [word]});
        assert_eq!(
            code(&mut server, "edit_keywords", arguments),
            "bad_arguments",
            "{word:?}"
        );
    }
    let many: Vec<String> = (0..33).map(|n| format!("w{n}")).collect();
    let arguments = json!({"paths": paths, "remove": many});
    assert_eq!(code(&mut server, "edit_keywords", arguments), "bad_arguments");
    for arguments in [
        json!({"paths": paths}),
        json!({"paths": paths, "add": ["Dog"], "remove": ["dog"]}),
    ] {
        let answer = call(&mut server, "edit_keywords", &arguments);
        assert_eq!(answer["error"]["code"], -32602, "{arguments}");
    }
    assert!(!fixture.sidecar("a").exists());
}

#[test]
fn keywords_take_the_spelling_of_the_folder_and_others_stay() {
    let fixture = Fixture::new("mcp-keywords");
    fixture.rated("a", "", &["Sea", "old"]);
    fixture.photo("b.cr3");
    let mut server = fixture.server();
    let paths = json!([fixture.path("a.cr3"), fixture.path("b.cr3")]);

    let reply = ok(
        &mut server,
        "edit_keywords",
        json!({"paths": paths, "add": ["sea", "new"], "remove": ["OLD"]}),
    );
    assert_eq!(
        reply["photos"][0]["changes"],
        json!([{"field": "keywords", "ok": true, "previous": ["old"], "current": ["new"]}])
    );
    assert_eq!(
        reply["photos"][1]["changes"],
        json!([{"field": "keywords", "ok": true, "previous": [], "current": ["Sea", "new"]}])
    );
    assert_eq!(fixture.words("a"), ["Sea", "new"]);
    assert_eq!(fixture.words("b"), ["Sea", "new"]);
    fixture.assert_photos_untouched();
}

#[test]
fn the_reply_names_the_hierarchical_keywords_that_were_removed() {
    let fixture = Fixture::new("mcp-keywords-hierarchy");
    for (base, words) in [("a", &["Dog", "Sea"][..]), ("b", &["Sea"][..])] {
        fixture.photo(&format!("{base}.cr3"));
        let document = xmp("xmlns:lr=\"http://ns.adobe.com/lightroom/1.0/\"", words).replace(
            "</rdf:Description>",
            "<lr:hierarchicalSubject><rdf:Bag><rdf:li>Animals|Dog</rdf:li><rdf:li>Places|Sea</rdf:li></rdf:Bag>\
</lr:hierarchicalSubject></rdf:Description>",
        );
        Fixture::write(&fixture.sidecar(base), document.as_bytes());
    }
    let mut server = fixture.server();
    let paths = json!([fixture.path("a.cr3"), fixture.path("b.cr3")]);

    let reply = ok(&mut server, "edit_keywords", json!({"paths": paths, "remove": ["dog"]}));
    assert_eq!(
        reply["photos"][0]["changes"],
        json!([{"field": "keywords", "ok": true, "previous": ["Dog", "Animals|Dog"], "current": []}])
    );
    assert_eq!(
        reply["photos"][1]["changes"],
        json!([{"field": "keywords", "ok": true, "previous": ["Animals|Dog"], "current": []}])
    );
    assert_eq!(reply["changed"], 2);
    for base in ["a", "b"] {
        let text = std::fs::read_to_string(fixture.sidecar(base)).expect("sidecar");
        assert!(!text.contains("Animals|Dog") && text.contains("Places|Sea"), "{text}");
    }
}

#[test]
fn ratings_that_are_off_save_nothing() {
    let fixture = Fixture::new("mcp-ratings-off");
    fixture.photo("a.cr3");
    fixture.ratings(false, false);
    let mut server = fixture.server();
    let paths = json!([fixture.path("a.cr3")]);
    for (name, arguments) in [
        ("set_marks", json!({"paths": paths, "rating": 1})),
        ("edit_keywords", json!({"paths": paths, "add": ["x"]})),
    ] {
        let reply = ok(&mut server, name, arguments);
        assert_eq!(change_code(&reply), "ratings_off", "{name}");
        assert_eq!(reply["failed"], 1);
    }
    assert!(!fixture.sidecar("a").exists());
}

#[test]
fn photos_without_a_sidecar_of_their_own_are_not_written() {
    let fixture = Fixture::new("mcp-no-sidecar");
    for name in ["lone.jpg", "raw.dng", "scan.tif", "cloud.cr3"] {
        fixture.photo(name);
    }
    Fixture::write(&fixture.sidecar("cloud"), xmp("", &[]).as_bytes());
    let mut server = fixture.server();
    let asked = ["lone.jpg", "raw.dng", "scan.tif", "cloud.cr3", "missing.cr3"];
    let paths: Vec<String> = asked.iter().map(|name| fixture.path(name)).collect();

    let reply = untried(&mut server, "set_marks", json!({"paths": paths, "rating": 1}));
    let codes: Vec<&str> = reply["photos"]
        .as_array()
        .expect("photos")
        .iter()
        .map(|photo| photo["error"]["code"].as_str().expect("code"))
        .collect();
    assert_eq!(
        codes,
        ["no_sidecar", "no_sidecar", "no_sidecar", "offline", "not_found"]
    );
    assert_eq!(reply["failed"], 5);
    for base in ["lone", "raw", "scan", "missing"] {
        assert!(!fixture.sidecar(base).exists(), "{base}");
    }
    assert_eq!(fixture.values("cloud").rating, None);
    fixture.assert_photos_untouched();
}

#[test]
fn a_new_sidecar_of_a_pair_starts_with_the_values_inside_the_jpeg() {
    let fixture = Fixture::new("mcp-write-pair");
    for base in ["a", "b"] {
        fixture.photo(&format!("{base}.cr3"));
        fixture.photo_holding(&format!("{base}.jpg"), &marked_jpeg());
    }
    fixture.ratings(true, true);
    let mut server = fixture.server();

    let reply = ok(
        &mut server,
        "set_marks",
        json!({"paths": [fixture.path("a.cr3")], "flag": "pick"}),
    );
    assert_eq!(reply["changed"], 1);
    let values = fixture.values("a");
    assert_eq!(values.rating, Rating::new(4));
    assert_eq!(values.flag, Some(Flag::Picked));
    assert_eq!(fixture.words("a"), ["Sea"]);

    let reply = ok(
        &mut server,
        "set_marks",
        json!({"paths": [fixture.path("b.cr3")], "rating": 0}),
    );
    assert_eq!(change_code(&reply), "value_in_jpeg");
    assert!(!fixture.sidecar("b").exists());
    fixture.assert_photos_untouched();
}

#[test]
fn a_sidecar_that_leads_outside_the_folder_is_not_written() {
    let fixture = Fixture::new("mcp-write-linked");
    fixture.rated("a", "xmp:Rating=\"2\"", &[]);
    let before = std::fs::read(fixture.sidecar("a")).expect("sidecar");
    *fixture.files.linked_out.lock().expect("linked") = Some("a.xmp");
    let mut server = fixture.server();

    let reply = untried(
        &mut server,
        "set_marks",
        json!({"paths": [fixture.path("a.cr3")], "rating": 5}),
    );
    assert_eq!(reply["photos"][0]["error"]["code"], "sidecar_outside");
    assert_eq!(std::fs::read(fixture.sidecar("a")).expect("sidecar"), before);
}

#[test]
fn a_jpeg_that_would_start_a_sidecar_is_checked_too() {
    let fixture = Fixture::new("mcp-write-seed-gates");
    for base in ["a", "away"] {
        fixture.photo(&format!("{base}.cr3"));
        fixture.photo_holding(&format!("{base}.jpg"), &marked_jpeg());
    }
    fixture.ratings(true, true);
    *fixture.files.linked_out.lock().expect("linked") = Some("a.jpg");
    let mut server = fixture.server();

    let paths = json!([fixture.path("a.cr3"), fixture.path("away.cr3")]);
    let reply = untried(&mut server, "set_marks", json!({"paths": paths, "flag": "pick"}));
    assert_eq!(reply["photos"][0]["error"]["code"], "outside_folders");
    assert_eq!(reply["photos"][1]["error"]["code"], "offline");
    assert!(!fixture.sidecar("a").exists());
    assert!(!fixture.sidecar("away").exists());
}

#[test]
fn a_call_that_does_not_fit_the_limit_writes_nothing() {
    let fixture = Fixture::new("mcp-write-limit");
    let paths: Vec<String> = (0..50)
        .map(|n| {
            let name = format!("p{n:02}.cr3");
            fixture.photo(&name);
            fixture.path(&name)
        })
        .collect();
    let mut server = fixture.server();
    // 5 times 50 and once 49 of the 300 writes.
    for _ in 0..5 {
        ok(&mut server, "set_marks", json!({"paths": paths, "rating": 3}));
    }
    ok(&mut server, "set_marks", json!({"paths": paths[..49], "rating": 3}));

    let arguments = json!({"paths": paths[..2], "rating": 5});
    assert_eq!(code(&mut server, "set_marks", arguments), "rate_limited");
    assert_eq!(fixture.values("p00").rating, Rating::new(3));
    assert_eq!(fixture.values("p01").rating, Rating::new(3));
    ok(&mut server, "set_marks", json!({"paths": paths[..1], "rating": 5}));

    // All 300 writes are taken now, and members count against the same limit.
    fixture.collections(&json!([{"name": "Trip", "members": [fixture.path("p00.cr3")]}]));
    let before = std::fs::read(fixture.paths.collections_file()).expect("collections");
    for (name, arguments) in [
        (
            "add_to_collection",
            json!({"name": "New", "paths": paths[..2], "create": true}),
        ),
        ("remove_from_collection", json!({"name": "Trip", "paths": paths[..2]})),
    ] {
        assert_eq!(code(&mut server, name, arguments), "rate_limited", "{name}");
    }
    assert_eq!(
        std::fs::read(fixture.paths.collections_file()).expect("collections"),
        before
    );
}

#[test]
fn a_swap_that_fails_half_way_keeps_the_old_sidecar() {
    let fixture = Fixture::new("mcp-write-swap");
    fixture.rated("a", "xmp:Rating=\"2\"", &[]);
    let before = std::fs::read(fixture.sidecar("a")).expect("sidecar");
    fixture.replacer.fail.store(true, Ordering::SeqCst);
    let mut server = fixture.server();

    let reply = ok(
        &mut server,
        "set_marks",
        json!({"paths": [fixture.path("a.cr3")], "rating": 5}),
    );
    assert_eq!(change_code(&reply), "write_failed");
    assert_eq!(reply["photos"][0]["ok"], false);
    assert!(!reply.to_string().contains("SECRET"), "{reply}");
    assert_eq!(std::fs::read(fixture.sidecar("a")).expect("sidecar"), before);
    fixture.assert_photos_untouched();
}

#[test]
fn a_sidecar_left_under_a_temporary_name_is_not_started_anew() {
    let fixture = Fixture::new("mcp-write-stranded");
    fixture.rated("a", "xmp:Rating=\"2\"", &["keep"]);
    fixture.photo("a.jpg");
    fixture.replacer.fail.store(true, Ordering::SeqCst);
    fixture.files.stuck.store(true, Ordering::SeqCst);
    let mut server = fixture.server();

    let paths = json!([fixture.path("a.cr3"), fixture.path("a.jpg")]);
    let arguments = json!({"paths": paths, "rating": 5, "flag": "pick"});
    let reply = ok(&mut server, "set_marks", arguments);
    for photo in 0..2 {
        for change in 0..2 {
            assert_eq!(
                reply["photos"][photo]["changes"][change]["error"]["code"], "stranded",
                "{reply}"
            );
        }
    }
    assert_eq!(reply["changed"], 0);
    assert_eq!(reply["failed"], 2);
    assert!(!reply.to_string().contains("SECRET"), "{reply}");
    assert!(!fixture.sidecar("a").exists());
    fixture.assert_photos_untouched();

    let log = fixture.log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].state, EntryState::Done);
    assert_eq!(log[0].photos.len(), 2);
    assert!(log[0].photos[0].unknown);
    assert!(log[0].photos[0].changes.is_empty());
    // Not tried, and still in its place.
    assert!(!log[0].photos[1].unknown);
    assert!(log[0].photos[1].changes.is_empty());
}

#[test]
fn a_photo_that_vanishes_during_the_write_is_warned_about() {
    let fixture = Fixture::new("mcp-write-vanish");
    fixture.rated("a", "xmp:Rating=\"2\"", &[]);
    *fixture.replacer.vanish.lock().expect("vanish") = Some(fixture.photos().join("a.cr3"));
    let mut server = fixture.server();

    let reply = ok(
        &mut server,
        "set_marks",
        json!({"paths": [fixture.path("a.cr3")], "rating": 5}),
    );
    assert_eq!(
        reply["photos"][0]["warning"],
        "The photo was moved or renamed at the same time; an .xmp file may be left behind."
    );
}

#[test]
fn a_hidden_name_answers_like_a_free_one_until_a_counted_call_would_create_it() {
    let fixture = Fixture::new("mcp-probe");
    let paths: Vec<String> = (0..50).map(|number| format!("{number}.jpg")).collect();
    for name in &paths {
        fixture.photo(name);
    }
    let paths: Vec<String> = paths.iter().map(|name| fixture.path(name)).collect();
    fixture.collections(&json!([{"name": "Hidden", "members": [r"Z:\elsewhere\x.jpg"]}]));
    let mut server = fixture.server();

    let ask = |name: &str| json!({"name": name, "paths": [r"Z:\elsewhere\x.jpg"], "create": true});
    let hidden = untried(&mut server, "add_to_collection", ask("Hidden"));
    let mut free = untried(&mut server, "add_to_collection", ask("Free"));
    free["name"] = json!("Hidden");
    assert_eq!(hidden, free);

    for _ in 0..6 {
        let arguments = json!({"name": "Trip", "paths": paths, "create": true});
        ok(&mut server, "add_to_collection", arguments);
    }
    let probe = json!({"name": "Hidden", "paths": [paths[0]], "create": true});
    assert_eq!(code(&mut server, "add_to_collection", probe), "rate_limited");
    assert_eq!(fixture.members("Hidden"), ["x.jpg"]);
}

#[test]
fn a_short_name_writes_no_second_sidecar_and_stores_no_member() {
    let fixture = Fixture::new("mcp-alias-write");
    fixture.photo("holiday raw picture.cr3");
    let alias = fixture.path("HOLIDA~1.CR3");
    // A volume without 8.3 names has nothing to refuse.
    if !Path::new(&alias).exists() {
        return;
    }
    let mut server = fixture.server();

    let reply = untried(&mut server, "set_marks", json!({"paths": [alias], "rating": 5}));
    assert_eq!(reply["photos"][0]["error"]["code"], "bad_path");
    let arguments = json!({"name": "Trip", "paths": [alias], "create": true});
    let reply = untried(&mut server, "add_to_collection", arguments);
    assert_eq!(reply["errors"][0]["error"]["code"], "bad_path");
    assert!(!fixture.sidecar("HOLIDA~1").exists());
    assert!(!fixture.sidecar("holiday raw picture").exists());
}

#[test]
fn collections_take_and_lose_both_files_of_a_pair() {
    let fixture = Fixture::new("mcp-members");
    Fixture::write(&fixture.paths.config_file, br#"{"RawPairMode":"PreferJpeg"}"#);
    for name in ["a.jpg", "c.cr3", "c.jpg"] {
        fixture.photo(name);
    }
    fixture.collections(&json!([
        {"name": "Trip", "members": [fixture.path("a.jpg")]},
        {"name": "Hidden", "members": [r"Z:\elsewhere\x.jpg"]},
    ]));
    let mut server = fixture.server();

    let raw = json!([fixture.path("c.cr3")]);
    let reply = ok(
        &mut server,
        "add_to_collection",
        json!({"name": " Trip ", "paths": raw}),
    );
    assert_eq!(
        reply,
        json!({"name": "Trip", "created": false, "added": 1, "already_there": 0, "errors": []})
    );
    assert_eq!(fixture.members("Trip"), ["a.jpg", "c.cr3", "c.jpg"]);
    let both = json!([fixture.path("c.jpg"), fixture.path("c.cr3")]);
    let reply = ok(&mut server, "add_to_collection", json!({"name": "trip", "paths": both}));
    assert_eq!(reply["added"], 0);
    assert_eq!(reply["already_there"], 1);

    for (name, create, expected) in [
        ("Hidden", false, "not_found"),
        ("Hidden", true, "name_taken"),
        ("New", false, "not_found"),
    ] {
        let arguments = json!({"name": name, "paths": raw, "create": create});
        assert_eq!(
            code(&mut server, "add_to_collection", arguments),
            expected,
            "{name} {create}"
        );
    }
    assert_eq!(fixture.members("Hidden"), ["x.jpg"]);
    let outside = json!({"name": "New", "paths": [r"Z:\elsewhere\x.jpg"], "create": true});
    let reply = untried(&mut server, "add_to_collection", outside);
    assert_eq!(reply["errors"][0]["error"]["code"], "outside_folders");
    assert_eq!(fixture.store().load().expect("collections").len(), 2);
    let reply = ok(
        &mut server,
        "add_to_collection",
        json!({"name": "New", "paths": raw, "create": true}),
    );
    assert_eq!(reply["created"], true);
    assert_eq!(reply["added"], 1);

    let jpeg = json!([fixture.path("c.jpg")]);
    let reply = ok(
        &mut server,
        "remove_from_collection",
        json!({"name": "Trip", "paths": jpeg}),
    );
    assert_eq!(
        reply,
        json!({"name": "Trip", "removed": 1, "not_there": 0, "errors": []})
    );
    assert_eq!(fixture.members("Trip"), ["a.jpg"]);
    fixture.assert_photos_untouched();

    // A photo that is gone from the disk can still be taken out; the empty collection stays.
    std::fs::remove_file(fixture.photos().join("a.jpg")).expect("remove");
    let gone = json!({"name": "Trip", "paths": [fixture.path("a.jpg")]});
    let reply = ok(&mut server, "remove_from_collection", gone);
    assert_eq!(reply["removed"], 1);
    assert!(fixture.members("Trip").is_empty());
    let hidden = json!({"name": "Hidden", "paths": jpeg});
    assert_eq!(code(&mut server, "remove_from_collection", hidden), "not_found");

    // Without a member there is nothing to take out, and nothing that adding could give away.
    let empty = json!({"name": "Trip", "paths": jpeg});
    assert_eq!(code(&mut server, "remove_from_collection", empty), "not_found");
    for (create, added, already_there) in [(false, 1, 0), (true, 0, 1)] {
        let arguments = json!({"name": "trip", "paths": raw, "create": create});
        let reply = ok(&mut server, "add_to_collection", arguments);
        assert_eq!(
            reply,
            json!({"name": "Trip", "created": false, "added": added, "already_there": already_there, "errors": []})
        );
    }
    assert_eq!(fixture.members("Trip"), ["c.cr3", "c.jpg"]);
    let reply = ok(
        &mut server,
        "remove_from_collection",
        json!({"name": "Trip", "paths": raw}),
    );
    assert_eq!(reply["removed"], 1);
    assert!(fixture.members("Trip").is_empty());
    let arguments = json!({"name": "Trip", "paths": raw, "create": true});
    let reply = ok(&mut server, "add_to_collection", arguments);
    assert_eq!((&reply["created"], &reply["added"]), (&json!(false), &json!(1)));
}

#[test]
fn writers_of_one_sidecar_at_the_same_time_lose_no_saved_keyword() {
    for app_writer in [false, true] {
        let fixture = Fixture::new("mcp-write-race");
        fixture.rated("a", "", &["start"]);
        let path = fixture.path("a.cr3");
        let barrier = Barrier::new(3);
        let by_server = |name: &str| {
            let mut server = fixture.server();
            barrier.wait();
            (0..5)
                .map(|n| {
                    let word = format!("{name}{n}");
                    let arguments = json!({"paths": [path], "add": [word]});
                    let answer = call(&mut server, "edit_keywords", &arguments);
                    // On a slow machine a call can give up waiting for the record of changes: nothing was written.
                    let saved = if answer["result"]["isError"] == true {
                        assert!(answer.to_string().contains("log_unavailable"), "{answer}");
                        false
                    } else {
                        structured(&answer, "edit_keywords")["photos"][0]["ok"] == true
                    };
                    (word, saved)
                })
                .collect::<Vec<_>>()
        };
        let by_app = |name: &str| {
            let writer = fixture.writer();
            barrier.wait();
            (0..5)
                .map(|n| {
                    let word = format!("{name}{n}");
                    let change = XmpChange::Keywords(KeywordEdit::adding(vec![word.clone()]));
                    let saved = writer.write(&path, &change, None).is_ok();
                    (word, saved)
                })
                .collect::<Vec<_>>()
        };
        let saved: Vec<(String, bool)> = thread::scope(|scope| {
            let first = scope.spawn(|| by_server("one"));
            let second = scope.spawn(|| by_server("two"));
            let third = scope.spawn(|| {
                if app_writer {
                    by_app("three")
                } else {
                    by_server("three")
                }
            });
            [first, second, third]
                .into_iter()
                .flat_map(|writer| writer.join().expect("writer"))
                .collect()
        });

        let words = fixture.words("a");
        assert!(words.iter().any(|word| word == "start"), "{words:?}");
        assert!(saved.iter().any(|(_, ok)| *ok));
        for (word, ok) in saved {
            assert!(!ok || words.contains(&word), "{word} {words:?}");
        }
        fixture.assert_photos_untouched();
    }
}

#[test]
fn the_sidecar_writes_of_the_server_go_through_the_lock_file() {
    let fixture = Fixture::new("mcp-write-lock");
    fixture.rated("a", "xmp:Rating=\"2\"", &[]);
    let before = std::fs::read(fixture.sidecar("a")).expect("sidecar");
    // A folder where the lock file belongs cannot be opened as one.
    std::fs::create_dir_all(fixture.paths.metadata_write_lock_file()).expect("folder");
    let mut server = fixture.server();

    let reply = ok(
        &mut server,
        "set_marks",
        json!({"paths": [fixture.path("a.cr3")], "rating": 5}),
    );
    assert_eq!(change_code(&reply), "write_failed");
    assert_eq!(std::fs::read(fixture.sidecar("a")).expect("sidecar"), before);
}

#[test]
fn writers_of_one_collection_at_the_same_time_lose_no_member() {
    let fixture = Fixture::new("mcp-members-race");
    for name in ["a.jpg", "b.jpg", "c.jpg", "d.jpg"] {
        fixture.photo(name);
    }
    fixture.collections(&json!([{"name": "Trip", "members": [fixture.path("a.jpg")]}]));
    let barrier = Barrier::new(3);
    thread::scope(|scope| {
        for name in ["b.jpg", "c.jpg"] {
            let (fixture, barrier) = (&fixture, &barrier);
            scope.spawn(move || {
                let mut server = fixture.server();
                barrier.wait();
                let arguments = json!({"name": "Trip", "paths": [fixture.path(name)]});
                ok(&mut server, "add_to_collection", arguments);
            });
        }
        scope.spawn(|| {
            let store = fixture.store();
            barrier.wait();
            store.add("Trip", &[fixture.path("d.jpg")]).expect("add");
        });
    });
    assert_eq!(fixture.members("Trip"), ["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    fixture.assert_photos_untouched();
}

/// A JPEG that holds the title `Old` inside, beside the marks of [`marked_jpeg`].
fn titled_jpeg() -> Vec<u8> {
    let change = XmpChange::Text(TextEdit {
        set: vec![(TextField::Title, vec!["Old".to_owned()])],
        only_if: Vec::new(),
    });
    patch_jpeg(&marked_jpeg(), &change, &LabelNames::default(), "2030-01-01T00:00:00Z")
        .expect("patch")
        .expect("a change")
}

#[test]
fn titles_and_captions_need_their_own_switch() {
    let fixture = Fixture::new("mcp-text-switch");
    fixture.photo("a.cr3");
    let mut server = fixture.server();
    let arguments = json!({"photos": [{"path": fixture.path("a.cr3"), "title": "x"}]});
    for (writes, texts, expected) in [(true, false, "texts_off"), (false, true, "writes_off")] {
        fixture.texts(writes, texts);
        assert_eq!(code(&mut server, "set_text", arguments.clone()), expected);
    }
    assert!(!fixture.sidecar("a").exists());
    fixture.texts(true, true);
    assert_eq!(ok(&mut server, "set_text", arguments)["changed"], 1);
}

#[test]
fn a_title_and_a_caption_of_several_lines_are_written_to_the_sidecar() {
    let fixture = Fixture::new("mcp-text-write");
    fixture.rated("a", "xmp:Rating=\"2\"", &["keep"]);
    fixture.texts(true, true);
    let mut server = fixture.server();
    let arguments = json!({"photos": [{"path": fixture.path("a.cr3"), "title": "Đà Lạt sương sớm",
        "caption": "Dòng một\r\nDòng hai"}]});

    let reply = ok(&mut server, "set_text", arguments.clone());
    assert_eq!(
        reply["photos"][0]["changes"],
        json!([
            {"field": "title", "ok": true, "previous": null, "previous_exact": true, "current": "Đà Lạt sương sớm"},
            {"field": "caption", "ok": true, "previous": null, "previous_exact": true,
                "current": "Dòng một\nDòng hai"},
        ])
    );
    assert_eq!((&reply["changed"], &reply["failed"]), (&json!(1), &json!(0)));
    assert_eq!(fixture.text("a", TextField::Title), ["Đà Lạt sương sớm"]);
    assert_eq!(fixture.text("a", TextField::Caption), ["Dòng một\nDòng hai"]);
    assert_eq!(fixture.values("a").rating, Rating::new(2));
    assert_eq!(fixture.words("a"), ["keep"]);

    let again = ok(&mut server, "set_text", arguments);
    assert_eq!(
        again["photos"][0]["changes"],
        json!([
            {"field": "title", "ok": true, "unchanged": true},
            {"field": "caption", "ok": true, "unchanged": true},
        ])
    );
    fixture.assert_photos_untouched();
}

#[test]
fn a_text_that_is_there_is_replaced_only_when_it_is_named() {
    let fixture = Fixture::new("mcp-text-replace");
    fixture.photo("a.cr3");
    fixture.texts(true, true);
    let mut server = fixture.server();
    let path = fixture.path("a.cr3");
    let set = |title: &str, expected: Option<&str>| match expected {
        None => json!({"photos": [{"path": path, "title": title}]}),
        Some(expected) => json!({"photos": [{"path": path, "title": title, "expected_title": expected}]}),
    };
    ok(&mut server, "set_text", set("Mine", None));
    let before = std::fs::read(fixture.sidecar("a")).expect("sidecar");

    for expected in [None, Some("mine"), Some("Mine ")] {
        let reply = ok(&mut server, "set_text", set("Theirs", expected));
        assert_eq!(change_code(&reply), "text_there", "{expected:?}");
        assert!(!reply.to_string().contains("Mine\""), "{reply}");
        assert_eq!(reply["failed"], 1);
        assert_eq!(std::fs::read(fixture.sidecar("a")).expect("sidecar"), before);
    }

    let reply = ok(&mut server, "set_text", set("Theirs", Some("Mine")));
    assert_eq!(
        reply["photos"][0]["changes"],
        json!([{"field": "title", "ok": true, "previous": "Mine", "previous_exact": true, "current": "Theirs"}])
    );
    assert_eq!(fixture.text("a", TextField::Title), ["Theirs"]);
}

#[test]
fn a_caption_is_replaced_only_when_it_is_named_and_a_crlf_names_a_line_feed() {
    let fixture = Fixture::new("mcp-text-replace-caption");
    fixture.photo("a.cr3");
    fixture.texts(true, true);
    let mut server = fixture.server();
    let path = fixture.path("a.cr3");
    ok(
        &mut server,
        "set_text",
        json!({"photos": [{"path": path, "caption": "a\nb"}]}),
    );
    let set = |expected: &str| json!({"photos": [{"path": path, "caption": "c", "expected_caption": expected}]});

    let reply = ok(&mut server, "set_text", set("a b"));
    assert_eq!(change_code(&reply), "text_there");
    assert_eq!(fixture.text("a", TextField::Caption), ["a\nb"]);

    let reply = ok(&mut server, "set_text", set("a\r\nb"));
    assert_eq!(
        reply["photos"][0]["changes"],
        json!([{"field": "caption", "ok": true, "previous": "a\nb", "previous_exact": true, "current": "c"}])
    );
    assert_eq!(fixture.text("a", TextField::Caption), ["c"]);
}

#[test]
fn the_text_of_the_jpeg_sent_again_is_not_reported_as_empty() {
    let fixture = Fixture::new("mcp-text-jpeg-same");
    fixture.photo("a.cr3");
    fixture.photo_holding("a.jpg", &titled_jpeg());
    fixture.ratings(true, true);
    fixture.texts(true, true);
    let mut server = fixture.server();

    let reply = ok(
        &mut server,
        "set_text",
        json!({"photos": [{"path": fixture.path("a.cr3"), "title": "Old"}]}),
    );
    assert_eq!(reply["photos"][0]["changes"], json!([{"field": "title", "ok": true}]));
    assert_eq!((&reply["changed"], &reply["failed"]), (&json!(1), &json!(0)));
    assert_eq!(fixture.text("a", TextField::Title), ["Old"]);
    fixture.assert_photos_untouched();
}

#[test]
fn a_text_that_only_the_jpeg_holds_is_not_hidden() {
    let fixture = Fixture::new("mcp-text-jpeg");
    fixture.photo("a.cr3");
    fixture.photo_holding("a.jpg", &titled_jpeg());
    fixture.ratings(true, true);
    fixture.texts(true, true);
    let mut server = fixture.server();
    let path = fixture.path("a.cr3");

    let reply = ok(
        &mut server,
        "set_text",
        json!({"photos": [{"path": path, "title": "New"}]}),
    );
    assert_eq!(change_code(&reply), "text_there");
    assert!(!fixture.sidecar("a").exists());

    let reply = ok(
        &mut server,
        "set_text",
        json!({"photos": [{"path": path, "title": "New", "caption": "Words"}]}),
    );
    assert_eq!(change_code(&reply), "text_there");
    assert_eq!(reply["photos"][0]["changes"][1]["ok"], true);
    assert_eq!(fixture.text("a", TextField::Title), ["Old"]);
    assert_eq!(fixture.text("a", TextField::Caption), ["Words"]);
    assert_eq!(fixture.values("a").rating, Rating::new(4));
    fixture.assert_photos_untouched();
}

#[test]
fn a_raw_does_not_call_a_text_empty_that_only_its_jpeg_holds() {
    for (mode, title_of_jpeg) in [("Separate", true), ("PreferRaw", false)] {
        let fixture = Fixture::new("mcp-text-jpeg-read");
        fixture.photo("a.cr3");
        fixture.photo_holding("a.jpg", &titled_jpeg());
        let config = json!({"RawPairMode": mode}).to_string();
        Fixture::write(&fixture.paths.config_file, config.as_bytes());
        fixture.ratings(true, true);
        fixture.texts(true, true);
        let mut server = fixture.server();
        let paths = json!([fixture.path("a.cr3"), fixture.path("a.jpg")]);

        let reply = ok(
            &mut server,
            "get_photo_info",
            json!({"paths": paths, "include_text": true}),
        );
        let given = |photo: usize| {
            let photo = &reply["photos"][photo];
            json!([
                photo["title"],
                photo["title_exact"],
                photo["caption"],
                photo["caption_exact"]
            ])
        };
        assert_eq!(given(0), json!([null, false, null, true]), "{mode}");
        // Shown as the RAW of the pair, the JPEG's text cannot be read by either name.
        let jpeg = if title_of_jpeg {
            json!(["Old", true, null, true])
        } else {
            json!([null, false, null, true])
        };
        assert_eq!(given(1), jpeg, "{mode}");
        fixture.assert_photos_untouched();
    }
}

#[test]
fn texts_that_would_remove_or_change_are_refused() {
    let fixture = Fixture::new("mcp-text-refused");
    fixture.photo("a.cr3");
    fixture.texts(true, true);
    let mut server = fixture.server();
    let path = fixture.path("a.cr3");

    let long_title = "x".repeat(257);
    let long_caption = "x".repeat(2001);
    let titles = [
        "",
        " ",
        "\t",
        "\n",
        "\u{3000}",
        "\u{200B}",
        "\u{200D}",
        "a\u{200D}",
        "a \u{200C}b",
        " padded",
        "a\nb",
        "a\u{202E}b",
        &long_title,
    ];
    let captions = [
        "",
        " \t\n",
        "\u{3000}",
        "a\n\nb",
        "a\tb",
        "a\rb",
        "a\u{200B}b",
        &long_caption,
    ];
    let entries = titles
        .iter()
        .map(|title| json!({"path": path, "title": title}))
        .chain(captions.iter().map(|caption| json!({"path": path, "caption": caption})))
        .chain([
            json!({"path": path}),
            json!({"path": path, "title": "x", "expected_title": ""}),
            json!({"path": path, "title": "x", "expected_caption": "y"}),
            json!({"path": path, "title": "x", "creator": "y"}),
        ]);
    for entry in entries {
        let arguments = json!({"photos": [entry]});
        assert_eq!(
            code(&mut server, "set_text", arguments.clone()),
            "bad_arguments",
            "{arguments}"
        );
    }
    let many: Vec<Value> = (0..51)
        .map(|n| json!({"path": fixture.path(&format!("{n}.cr3")), "title": "x"}))
        .collect();
    let slashes = path.replace('\\', "/").to_uppercase();
    for photos in [
        json!([]),
        json!(many),
        json!([{"path": path, "title": "x"}, {"path": slashes, "caption": "y"}]),
    ] {
        let arguments = json!({"photos": photos});
        assert_eq!(code(&mut server, "set_text", arguments), "bad_arguments");
    }
    assert!(!fixture.sidecar("a").exists());
}

#[test]
fn joiners_between_visible_characters_and_the_longest_texts_are_written() {
    let fixture = Fixture::new("mcp-text-joiners");
    fixture.texts(true, true);
    let longest = "x".repeat(256);
    let titles = [
        "\u{1F468}\u{200D}\u{1F469}",
        "\u{2764}\u{FE0F}\u{200D}\u{1F525}",
        "\u{645}\u{6CC}\u{200C}\u{62E}",
        longest.as_str(),
    ];
    let mut server = fixture.server();
    for (n, title) in titles.iter().enumerate() {
        let base = format!("p{n}");
        fixture.photo(&format!("{base}.cr3"));
        let arguments = json!({"photos": [{"path": fixture.path(&format!("{base}.cr3")), "title": title,
            "caption": "c".repeat(2000)}]});
        assert_eq!(ok(&mut server, "set_text", arguments)["failed"], 0, "{title}");
        assert_eq!(fixture.text(&base, TextField::Title), [*title]);
    }
}

#[test]
fn photos_that_share_a_sidecar_or_have_none_are_not_written_twice() {
    let fixture = Fixture::new("mcp-text-shared");
    for name in ["a.cr3", "a.jpg", "lone.jpg"] {
        fixture.photo(name);
    }
    fixture.texts(true, true);
    let mut server = fixture.server();
    let photos = json!([
        {"path": fixture.path("a.cr3"), "title": "raw"},
        {"path": fixture.path("a.jpg"), "title": "jpeg"},
        {"path": fixture.path("lone.jpg"), "title": "x"},
    ]);

    let reply = ok(&mut server, "set_text", json!({"photos": photos}));
    assert_eq!(reply["photos"][1]["error"]["code"], "same_sidecar");
    assert_eq!(reply["photos"][2]["error"]["code"], "no_sidecar");
    assert_eq!((&reply["changed"], &reply["failed"]), (&json!(1), &json!(2)));
    assert_eq!(fixture.text("a", TextField::Title), ["raw"]);
    assert!(!fixture.sidecar("lone").exists());
    fixture.assert_photos_untouched();
}

#[test]
fn texts_keep_the_ratings_switch_the_limit_and_the_stranded_rule() {
    let fixture = Fixture::new("mcp-text-rules");
    fixture.rated("a", "xmp:Rating=\"2\"", &[]);
    fixture.texts(true, true);
    let mut server = fixture.server();
    let arguments = json!({"photos": [{"path": fixture.path("a.cr3"), "title": "x", "caption": "y"}]});

    fixture.ratings(false, false);
    let reply = ok(&mut server, "set_text", arguments.clone());
    assert_eq!(change_code(&reply), "ratings_off");
    assert!(fixture.text("a", TextField::Title).is_empty());
    fixture.ratings(true, false);

    // 1 write is taken above; 299 more fill the window.
    let paths: Vec<String> = (0..50)
        .map(|n| {
            let name = format!("p{n:02}.cr3");
            fixture.photo(&name);
            fixture.path(&name)
        })
        .collect();
    for _ in 0..5 {
        ok(&mut server, "set_marks", json!({"paths": paths, "rating": 3}));
    }
    ok(&mut server, "set_marks", json!({"paths": paths[..49], "rating": 3}));
    assert_eq!(code(&mut server, "set_text", arguments.clone()), "rate_limited");
    assert!(fixture.text("a", TextField::Title).is_empty());

    let mut server = fixture.server();
    fixture.replacer.fail.store(true, Ordering::SeqCst);
    fixture.files.stuck.store(true, Ordering::SeqCst);
    let reply = ok(&mut server, "set_text", arguments);
    for change in 0..2 {
        assert_eq!(
            reply["photos"][0]["changes"][change]["error"]["code"], "stranded",
            "{reply}"
        );
    }
    assert!(!fixture.sidecar("a").exists());
    fixture.assert_photos_untouched();
}

#[test]
fn a_text_is_kept_while_the_jpeg_cannot_be_read() {
    // Two ratings that contradict each other: the XMP is refused as a whole.
    let packet = concat!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
        r#"<rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="1"/>"#,
        r#"<rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2"/>"#,
        "</rdf:RDF></x:xmpmeta>"
    );
    let header = b"http://ns.adobe.com/xap/1.0/\0";
    let length = u16::try_from(2 + header.len() + packet.len()).expect("one segment");
    let jpeg = [
        &[0xFF, 0xD8, 0xFF, 0xE1][..],
        &length.to_be_bytes(),
        header,
        packet.as_bytes(),
        &[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 7, 0xFF, 0xD9],
    ]
    .concat();
    let fixture = Fixture::new("mcp-text-jpeg-refused");
    fixture.photo("a.cr3");
    fixture.photo_holding("a.jpg", &jpeg);
    fixture.texts(true, true);
    let mut server = fixture.server();
    let path = fixture.path("a.cr3");

    for expected in [None, Some("Old")] {
        let mut photo = json!({"path": path, "title": "New"});
        if let Some(expected) = expected {
            photo["expected_title"] = json!(expected);
        }
        let reply = ok(&mut server, "set_text", json!({"photos": [photo]}));
        assert_eq!(change_code(&reply), "text_there", "{expected:?}");
        assert!(!fixture.sidecar("a").exists());
    }
    fixture.assert_photos_untouched();
}

#[test]
fn a_text_of_the_jpeg_is_not_hidden_with_writing_into_jpeg_files_off() {
    let fixture = Fixture::new("mcp-text-jpeg-off");
    fixture.photo("a.cr3");
    fixture.photo_holding("a.jpg", &titled_jpeg());
    fixture.texts(true, true);
    let mut server = fixture.server();
    let path = fixture.path("a.cr3");

    let reply = ok(
        &mut server,
        "set_text",
        json!({"photos": [{"path": path, "title": "New"}]}),
    );
    assert_eq!(change_code(&reply), "text_there");
    assert!(!fixture.sidecar("a").exists());

    let reply = ok(
        &mut server,
        "get_photo_info",
        json!({"paths": [path], "include_text": true}),
    );
    let photo = &reply["photos"][0];
    assert_eq!((&photo["title"], &photo["title_exact"]), (&json!(null), &json!(false)));
    assert_eq!(
        (&photo["caption"], &photo["caption_exact"]),
        (&json!(null), &json!(true))
    );

    let reply = ok(
        &mut server,
        "set_text",
        json!({"photos": [{"path": path, "title": "New", "expected_title": "Old"}]}),
    );
    assert_eq!(reply["changed"], 1);
    assert_eq!(fixture.text("a", TextField::Title), ["New"]);
    fixture.assert_photos_untouched();
}

/// One call of each tool that changes something, over `a.cr3` (a member of `Trip`) and `b.cr3`.
fn every_change(fixture: &Fixture) -> [(&'static str, Value); 5] {
    let (a, b) = (fixture.path("a.cr3"), fixture.path("b.cr3"));
    [
        ("set_marks", json!({"paths": [a], "rating": 5})),
        (
            "edit_keywords",
            json!({"paths": [a], "add": ["Biển"], "remove": ["keep"]}),
        ),
        ("set_text", json!({"photos": [{"path": a, "title": "Biển chiều"}]})),
        ("add_to_collection", json!({"name": "Trip", "paths": [b]})),
        ("remove_from_collection", json!({"name": "Trip", "paths": [a]})),
    ]
}

fn two_rated(label: &str) -> Fixture {
    let fixture = Fixture::new(label);
    fixture.rated("a", "xmp:Rating=\"2\"", &["keep"]);
    fixture.rated("b", "xmp:Rating=\"3\"", &[]);
    fixture.texts(true, true);
    fixture.collections(&json!([{"name": "Trip", "members": [fixture.path("a.cr3")]}]));
    fixture
}

fn rating(stars: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(stars).expect("stars"))
}

#[test]
fn what_each_tool_replaced_is_recorded() {
    let fixture = two_rated("mcp-log-tools");
    let mut server = fixture.server();
    for (name, arguments) in every_change(&fixture) {
        let reply = ok(&mut server, name, arguments);
        assert_eq!(reply.get("warning"), None, "{name}");
    }

    let log = fixture.log();
    let tools: Vec<&str> = log.iter().map(|entry| entry.tool.as_str()).collect();
    assert_eq!(
        tools,
        [
            "remove_from_collection",
            "add_to_collection",
            "set_text",
            "edit_keywords",
            "set_marks",
        ]
    );
    assert!(log.iter().all(|entry| entry.state == EntryState::Done));

    let removed = log[0].collection.as_ref().expect("collection");
    assert_eq!((removed.name.as_str(), removed.created), ("Trip", false));
    assert!(removed.added.is_empty());
    assert!(removed.removed.len() == 1 && removed.removed[0].ends_with("a.cr3"));
    let added = log[1].collection.as_ref().expect("collection");
    assert!(added.added.len() == 1 && added.added[0].ends_with("b.cr3"));
    assert!(added.removed.is_empty());

    let title = |values: &[&str]| {
        XmpChange::Text(TextEdit {
            set: vec![(
                TextField::Title,
                values.iter().map(|value| (*value).to_owned()).collect(),
            )],
            only_if: Vec::new(),
        })
    };
    let text = &log[2].photos[0].changes[0];
    assert_eq!(text.previous, Some(title(&[])));
    assert_eq!(text.written, title(&["Biển chiều"]));

    let Some(XmpChange::Keywords(written)) = log[3].photos[0].changes.first().map(|change| &change.written) else {
        panic!("keywords");
    };
    assert_eq!(written.add, ["Biển"]);
    assert_eq!(written.remove, ["keep"]);

    let marks = &log[4].photos[0];
    assert!(marks.path.ends_with("a.cr3"));
    assert_eq!(marks.state, PhotoState::Done);
    assert!(!marks.unknown);
    assert_eq!(marks.changes.len(), 1);
    assert_eq!(marks.changes[0].previous, Some(rating(2)));
    assert_eq!(marks.changes[0].written, rating(5));
    assert!(!marks.changes[0].undone);

    // Paths, values and names: nothing else is in a file.
    let file = fixture
        .paths
        .assistant_changes_dir()
        .join(format!("{}.json", log[4].id));
    let stored: Value = serde_json::from_slice(&std::fs::read(file).expect("entry")).expect("JSON");
    let keys = |value: &Value| {
        let mut keys: Vec<String> = value.as_object().expect("object").keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(keys(&stored), ["id", "photos", "state", "time", "tool", "version"]);
    assert_eq!(keys(&stored["photos"][0]), ["changes", "path", "state", "unknown"]);
    assert_eq!(
        keys(&stored["photos"][0]["changes"][0]),
        ["previous", "undone", "written"]
    );
}

#[test]
fn a_call_that_changes_nothing_leaves_no_entry() {
    let fixture = two_rated("mcp-log-nothing");
    let mut server = fixture.server();
    let (a, b) = (fixture.path("a.cr3"), fixture.path("b.cr3"));
    ok(&mut server, "set_marks", json!({"paths": [a], "rating": 2}));
    ok(&mut server, "add_to_collection", json!({"name": "Trip", "paths": [a]}));
    ok(
        &mut server,
        "remove_from_collection",
        json!({"name": "Trip", "paths": [b]}),
    );
    fixture.ratings(false, false);
    ok(&mut server, "set_marks", json!({"paths": [a], "rating": 5}));
    assert!(fixture.log().is_empty());
}

#[test]
fn nothing_is_changed_when_the_record_cannot_be_written() {
    let fixture = two_rated("mcp-log-blocked");
    // A file where the folder of the log belongs.
    Fixture::write(&fixture.paths.assistant_changes_dir(), b"");
    let files = || {
        [
            fixture.sidecar("a"),
            fixture.sidecar("b"),
            fixture.paths.collections_file(),
        ]
        .map(|file| std::fs::read(file).expect("file"))
    };
    let before = files();
    let mut server = fixture.server();
    for (name, arguments) in every_change(&fixture) {
        assert_eq!(code(&mut server, name, arguments), "log_unavailable", "{name}");
    }
    assert!(files() == before);
}

#[test]
fn the_old_values_are_on_disk_before_the_next_photo_is_written() {
    let fixture = two_rated("mcp-log-order");
    *fixture.replacer.watched.lock().expect("watched") = Some(fixture.paths.assistant_changes_dir());
    let mut server = fixture.server();
    let paths = json!([fixture.path("a.cr3"), fixture.path("b.cr3")]);
    ok(&mut server, "set_marks", json!({"paths": paths, "rating": 5}));

    let seen = fixture.replacer.seen.lock().expect("seen");
    assert_eq!(seen.len(), 2);
    let during = |swap: usize| {
        assert_eq!(seen[swap].len(), 1);
        seen[swap][0].clone()
    };
    let first = during(0);
    assert_eq!(first["state"], "writing");
    assert_eq!(first["photos"][0]["state"], "trying");
    assert_eq!(first["photos"][1]["state"], "waiting");
    let second = during(1);
    assert_eq!(second["photos"][0]["state"], "done");
    assert_eq!(
        second["photos"][0]["changes"][0]["previous"],
        json!({"kind": "rating", "value": 2})
    );
    assert_eq!(second["photos"][1]["state"], "trying");
}

#[test]
fn a_record_that_fails_during_a_call_stops_the_writing() {
    // Writes that work: the entry, then "trying" and "done" of each photo.
    for writes in [1, 2, 3] {
        let fixture = two_rated("mcp-log-lost");
        *fixture.files.log_writes.lock().expect("log") = Some(writes);
        let before = std::fs::read(fixture.sidecar("b")).expect("sidecar");
        let mut server = fixture.server();
        let paths = json!([fixture.path("a.cr3"), fixture.path("b.cr3")]);
        let arguments = json!({"paths": paths, "rating": 5});
        let reply = if writes == 1 {
            untried(&mut server, "set_marks", arguments)
        } else {
            ok(&mut server, "set_marks", arguments)
        };

        assert_eq!(reply["photos"][1]["error"]["code"], "log_unavailable", "{writes}");
        assert_eq!(std::fs::read(fixture.sidecar("b")).expect("sidecar"), before);
        assert!(!reply.to_string().contains("SECRET"), "{reply}");
        let note = reply["note"].as_str().expect("note");
        assert_eq!(note.contains("Not every old value"), writes == 2, "{writes} {note}");
        assert_eq!(
            note.contains("The old values are recorded"),
            writes != 2,
            "{writes} {note}"
        );
        let log = fixture.log();
        match writes {
            1 => {
                assert_eq!(reply["photos"][0]["error"]["code"], "log_unavailable");
                assert_eq!(fixture.values("a").rating, Rating::new(2));
                assert!(log.is_empty());
            }
            2 => {
                assert_eq!(reply["photos"][0]["ok"], true);
                assert_eq!(
                    reply["photos"][0]["warning"],
                    "The change was made, but what it replaced could not be recorded."
                );
                assert_eq!(fixture.values("a").rating, Rating::new(5));
                assert_eq!(log[0].state, EntryState::Writing);
                assert_eq!(log[0].photos[0].state, PhotoState::Trying);
            }
            _ => {
                assert_eq!(reply["photos"][0].get("warning"), None);
                assert_eq!(log[0].state, EntryState::Writing);
                assert_eq!(log[0].photos[0].state, PhotoState::Done);
                assert_eq!(log[0].photos[0].changes[0].previous, Some(rating(2)));
                assert_eq!(log[0].photos[1].state, PhotoState::Waiting);
            }
        }
    }
}

#[test]
fn members_that_could_not_be_recorded_afterwards_are_warned_about() {
    let fixture = two_rated("mcp-log-members");
    *fixture.files.log_writes.lock().expect("log") = Some(1);
    let mut server = fixture.server();
    let arguments = json!({"name": "Trip", "paths": [fixture.path("b.cr3")]});
    let reply = ok(&mut server, "add_to_collection", arguments);
    assert_eq!(
        reply["warning"],
        "The change was made, but what it replaced could not be recorded."
    );
    assert_eq!(fixture.members("Trip"), ["a.cr3", "b.cr3"]);
    let log = fixture.log();
    assert_eq!(log[0].state, EntryState::Writing);
    let asked = log[0].collection.as_ref().expect("collection");
    assert!(asked.added.len() == 1 && asked.added[0].ends_with("b.cr3"));
    assert!(asked.removed.is_empty());
}

#[test]
fn members_taken_out_are_on_record_when_the_end_cannot_be_saved() {
    let fixture = two_rated("mcp-log-removed");
    *fixture.files.log_writes.lock().expect("log") = Some(1);
    let mut server = fixture.server();
    let arguments = json!({"name": "Trip", "paths": [fixture.path("a.cr3")]});
    let reply = ok(&mut server, "remove_from_collection", arguments);
    assert_eq!(reply["removed"], 1);
    assert!(fixture.members("Trip").is_empty());
    let log = fixture.log();
    assert_eq!(log[0].state, EntryState::Writing);
    let asked = log[0].collection.as_ref().expect("collection");
    assert!(asked.removed.len() == 1 && asked.removed[0].ends_with("a.cr3"));
}

#[test]
fn a_call_that_changes_nothing_costs_a_full_log_no_entry() {
    let fixture = two_rated("mcp-log-full");
    let log = AssistantLog::new(fixture.files.clone(), fixture.paths.assistant_changes_dir());
    let (time, _) = DateTimeUtc::parse_json("2026-01-01T00:00:00Z").expect("time");
    for _ in 0..MAX_ENTRIES {
        let mut entry = Entry {
            id: String::new(),
            time,
            tool: "set_marks".to_owned(),
            state: EntryState::Done,
            photos: Vec::new(),
            collection: None,
        };
        log.begin(&mut entry).expect("begin");
    }
    let oldest = fixture.log().pop().expect("oldest").id;
    let mut server = fixture.server();
    let a = fixture.path("a.cr3");

    ok(&mut server, "set_marks", json!({"paths": [a], "rating": 2}));
    let kept = fixture.log();
    assert_eq!(kept.len(), MAX_ENTRIES);
    assert!(kept.iter().any(|entry| entry.id == oldest));

    ok(&mut server, "set_marks", json!({"paths": [a], "rating": 5}));
    let kept = fixture.log();
    assert_eq!(kept.len(), MAX_ENTRIES);
    assert!(!kept.iter().any(|entry| entry.id == oldest));
}

#[test]
fn a_packaged_server_changes_nothing_and_still_reads() {
    let mut fixture = two_rated("mcp-packaged");
    fixture.packaged = true;
    let files =
        || [fixture.sidecar("a"), fixture.paths.collections_file()].map(|file| std::fs::read(file).expect("file"));
    let before = files();
    let mut server = fixture.server();
    for (name, arguments) in every_change(&fixture) {
        assert_eq!(code(&mut server, name, arguments), "packaged_client", "{name}");
    }
    assert!(files() == before);
    assert!(!fixture.paths.assistant_changes_dir().exists());

    let status = ok(&mut server, "photoreview_status", json!({}));
    let blocked = status["changes_blocked"].as_str().expect("reason");
    assert!(blocked.contains("inside its own package"), "{blocked}");
    let info = ok(&mut server, "get_photo_info", json!({"paths": [fixture.path("a.cr3")]}));
    assert_eq!(info["photos"][0]["can_write"], false);
    assert_eq!(info["photos"][0]["write_note"], status["changes_blocked"]);
    ok(&mut server, "list_collections", json!({}));
}
