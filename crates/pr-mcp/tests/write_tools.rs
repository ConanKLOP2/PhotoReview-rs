//! The tools that write marks, keywords and collection members, over real files under a `TempRoot`.

use std::collections::BTreeMap;
use std::io::{self, BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use pr_app::coordinators::develop::EditLook;
use pr_app::coordinators::metadata::{MetadataWriter, SettingsMetadataWriter};
use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError, ReducedPictureSource};
use pr_core::abstractions::{
    AppendStream, FileReplacer, FileStat, FileSystem, ReadSeek, SourceReadPriority, SystemClock,
};
use pr_core::app_paths::AppPaths;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::metadata::{Flag, KeywordEdit, Label, LabelNames, Rating, XmpChange, XmpMetadata, patch_jpeg, read};
use pr_core::settings::app_settings::EnglishSettingsTexts;
use pr_core::sync::CancelToken;
use pr_imaging::metadata_reader::{ExifRead, ExifReader};
use pr_mcp::tools::specs;
use pr_mcp::{Server, Services, serve};
use pr_test_support::TempRoot;
use serde_json::{Value, json};

struct Unused;

impl ExifReader for Unused {
    fn read_exif(&self, _: &str, _: SourceReadPriority) -> ExifRead {
        ExifRead::Absent
    }
}

impl ReducedPictureSource for Unused {
    fn render(
        &self,
        _: &str,
        _: Option<EditLook>,
        _: i32,
        _: &CancelToken,
    ) -> Result<ReducedPicture, ReducedPictureError> {
        Err(ReducedPictureError::Missing)
    }
}

/// Held by every swap, so that the two steps of one never mix with those of another.
static SWAP: Mutex<()> = Mutex::new(());

/// `ReplaceFileW` in miniature; the target is there at every moment of a swap that works.
#[derive(Default)]
struct Replacer {
    /// The swap stops after the target was moved away.
    fail: AtomicBool,
    /// Removed right after the next swap, as if renamed by another program.
    vanish: Mutex<Option<PathBuf>>,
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
        });
        send(
            &mut server,
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}}),
        );
        server
    }
}

fn xmp(attributes: &str, keywords: &[&str]) -> String {
    let items: String = keywords.iter().map(|word| format!("<rdf:li>{word}</rdf:li>")).collect();
    let subject = if keywords.is_empty() {
        String::new()
    } else {
        format!("<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>")
    };
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
<rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" \
xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:xmpDM=\"http://ns.adobe.com/xmp/1.0/DynamicMedia/\" \
{attributes}>{subject}</rdf:Description></rdf:RDF></x:xmpmeta>"
    )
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

fn send(server: &mut Server, message: &Value) -> Value {
    let mut reader = BufReader::new(Cursor::new(format!("{message}\n").into_bytes()));
    let mut output = Vec::new();
    serve(&mut reader, &mut output, server).expect("serve");
    serde_json::from_slice(&output).expect("one answer")
}

fn call(server: &mut Server, name: &str, arguments: &Value) -> Value {
    send(
        server,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}}),
    )
}

/// Checks types, `required` and `additionalProperties`, the parts of JSON Schema the tools use.
fn check_schema(schema: &Value, value: &Value, at: &str) {
    let fits = |kind: &str| match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        other => panic!("{at}: unexpected schema type {other}"),
    };
    let allowed = match &schema["type"] {
        Value::Array(kinds) => kinds.iter().any(|kind| fits(kind.as_str().expect("type"))),
        kind => fits(kind.as_str().expect("type")),
    };
    assert!(allowed, "{at}: {value} is not {}", schema["type"]);
    if let Some(object) = value.as_object() {
        for name in schema["required"].as_array().into_iter().flatten() {
            let name = name.as_str().expect("name");
            assert!(object.contains_key(name), "{at}: {name} is missing");
        }
        for (name, value) in object {
            match schema["properties"].get(name) {
                Some(schema) => check_schema(schema, value, name),
                None => assert_ne!(schema["additionalProperties"], false, "{at}: {name} is extra"),
            }
        }
    }
    for item in value.as_array().into_iter().flatten() {
        check_schema(&schema["items"], item, at);
    }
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
                    let saved = ok(&mut server, "edit_keywords", arguments)["photos"][0]["ok"] == true;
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
