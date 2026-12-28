//! Printing: page geometry, the bands and the job state machine against a fake GDI. The `#[ignore]` test prints to
//! "Microsoft Print to PDF" into a file in a TempRoot and uses no other printer.
#![cfg(windows)]

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::output::print_dialog::{PrinterChoice, PrinterSettings};
use pr_platform_win::output::print_spool::{
    Band, DestRect, DeviceGeometry, GdiApi, GdiPrintTarget, MAX_BAND_BYTES, PrintError, PrintTarget, bands,
};
use pr_test_support::TempRoot;

fn a4_600() -> DeviceGeometry {
    DeviceGeometry {
        page_width: 4961,
        page_height: 7016,
        offset_x: 118,
        offset_y: 100,
        printable_width: 4724,
        printable_height: 6784,
        dpi_x: 600,
        dpi_y: 600,
    }
}

fn close_to(actual: (f64, f64), expected: (f64, f64)) {
    assert!((actual.0 - expected.0).abs() < 1e-9, "{actual:?} {expected:?}");
    assert!((actual.1 - expected.1).abs() < 1e-9, "{actual:?} {expected:?}");
}

#[test]
fn geometry_gives_millimetres_and_the_physical_page_in_device_pixels() {
    let portrait = a4_600();
    close_to(portrait.paper_mm(), (210.015_666_666_666_65, 297.010_666_666_666_7));
    close_to(portrait.printable_mm(), (199.982_666_666_666_66, 287.189_333_333_333_3));
    close_to(portrait.offset_mm(), (4.995_333_333_333_333, 100.0 * 25.4 / 600.0));
    assert_eq!(
        portrait.page_destination(),
        DestRect {
            x: -118,
            y: -100,
            width: 4961,
            height: 7016
        }
    );

    // Landscape is what the driver reports: the sides swap.
    let landscape = DeviceGeometry {
        page_width: 7016,
        page_height: 4961,
        offset_x: 100,
        offset_y: 118,
        printable_width: 6784,
        printable_height: 4724,
        ..portrait
    };
    close_to(landscape.paper_mm(), (297.010_666_666_666_7, 210.015_666_666_666_65));
    assert_eq!(
        landscape.page_destination(),
        DestRect {
            x: -100,
            y: -118,
            width: 7016,
            height: 4961
        }
    );
}

#[test]
fn geometry_refuses_what_a_broken_driver_reports() {
    let good = a4_600();
    assert_eq!(good.validate(), Ok(good));
    let broken = [
        DeviceGeometry { dpi_x: 0, ..good },
        DeviceGeometry { dpi_y: 0, ..good },
        DeviceGeometry { page_width: 0, ..good },
        DeviceGeometry {
            page_height: -1,
            ..good
        },
        DeviceGeometry {
            printable_height: 0,
            ..good
        },
        DeviceGeometry {
            page_width: i32::MAX,
            ..good
        },
        DeviceGeometry { offset_x: -1, ..good },
        DeviceGeometry { offset_y: 7016, ..good },
    ];
    for geometry in broken {
        assert!(
            matches!(geometry.validate(), Err(PrintError::BadDevice(_))),
            "{geometry:?}"
        );
    }
}

fn band(src_y: i32, src_rows: i32, dest_y: i32, dest_height: i32) -> Band {
    Band {
        src_y,
        src_rows,
        dest_y,
        dest_height,
    }
}

#[test]
fn bands_of_a_page_share_their_edges() {
    let dest = a4_600().page_destination();
    assert_eq!(
        bands(4096, 2500, dest),
        Ok(vec![
            band(0, 1024, -100, 2873),
            band(1024, 1024, 2773, 2874),
            band(2048, 452, 5647, 1269)
        ])
    );
    assert_eq!(
        bands(2480, 3508, dest),
        Ok(vec![
            band(0, 1691, -100, 3382),
            band(1691, 1691, 3282, 3382),
            band(3382, 126, 6664, 252)
        ])
    );
}

#[test]
fn bands_cover_every_row_once_within_the_size_limit() {
    let dest = DestRect {
        x: 0,
        y: -7,
        width: 100,
        height: 224_000,
    };
    for (width, height) in [(1, 1), (640, 480), (4961, 7016), (9999, 12_345), (4_194_304, 3)] {
        let plan = bands(width, height, dest).expect("a plan");
        let mut next_row = 0;
        let mut next_edge = dest.y;
        for part in plan {
            assert_eq!((part.src_y, part.dest_y), (next_row, next_edge));
            assert!(part.src_rows > 0);
            assert!(width as usize * 4 * part.src_rows as usize <= MAX_BAND_BYTES);
            next_row += part.src_rows;
            next_edge += part.dest_height;
        }
        assert_eq!((next_row, next_edge), (height, dest.y + dest.height));
    }
    assert!(bands(0, 10, dest).is_err());
    assert!(bands(10, 0, dest).is_err());
    assert!(bands(4_194_305, 1, dest).is_err());
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Open,
    StartDoc(String),
    StartPage,
    /// Destination, band, first byte and length of what was handed over.
    Draw(DestRect, Band, u8, usize),
    EndPage,
    EndDoc,
    AbortDoc,
    Close,
}

#[derive(Debug)]
struct FakeGdi {
    log: Rc<RefCell<Vec<Call>>>,
    fail: Option<&'static str>,
}

impl FakeGdi {
    fn record(&self, call: Call, name: &'static str) -> Result<(), PrintError> {
        self.log.borrow_mut().push(call);
        if self.fail == Some(name) {
            return Err(PrintError::Gdi {
                call: name,
                detail: "fake".to_owned(),
            });
        }
        Ok(())
    }
}

impl GdiApi for FakeGdi {
    fn open(&mut self, _choice: &PrinterChoice) -> Result<DeviceGeometry, PrintError> {
        self.record(Call::Open, "open").map(|()| a4_600())
    }
    fn start_doc(&mut self, title: &str, _output: Option<&Path>) -> Result<(), PrintError> {
        self.record(Call::StartDoc(title.to_owned()), "start_doc")
    }
    fn start_page(&mut self) -> Result<(), PrintError> {
        self.record(Call::StartPage, "start_page")
    }
    fn draw(&mut self, dest: DestRect, part: Band, _width: i32, pixels: &[u8]) -> Result<(), PrintError> {
        let first = pixels.first().copied().unwrap_or_default();
        self.record(Call::Draw(dest, part, first, pixels.len()), "draw")
    }
    fn end_page(&mut self) -> Result<(), PrintError> {
        self.record(Call::EndPage, "end_page")
    }
    fn end_doc(&mut self) -> Result<(), PrintError> {
        self.record(Call::EndDoc, "end_doc")
    }
    fn abort_doc(&mut self) {
        self.log.borrow_mut().push(Call::AbortDoc);
    }
    fn close(&mut self) {
        self.log.borrow_mut().push(Call::Close);
    }
}

fn choice(name: &str) -> PrinterChoice {
    PrinterChoice {
        name: name.to_owned(),
        driver: "winspool".to_owned(),
        settings: PrinterSettings::default(),
        geometry: DeviceGeometry::default(),
        copies: 1,
    }
}

fn job(fail: Option<&'static str>) -> (GdiPrintTarget<FakeGdi>, Rc<RefCell<Vec<Call>>>) {
    let log = Rc::new(RefCell::new(Vec::new()));
    let device = FakeGdi { log: log.clone(), fail };
    (GdiPrintTarget::with_device(choice("fake"), device), log)
}

fn page(width: i32, height: i32) -> PixelBuffer {
    PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("page")
}

/// A page whose rows each start with a byte naming the row.
fn marked_page(width: i32, height: i32) -> PixelBuffer {
    let mut marked = page(width, height);
    let stride = width as usize * 4;
    for (y, row) in marked.bytes_mut().expect("pixels").chunks_mut(stride).enumerate() {
        row[0] = (y % 251) as u8;
    }
    marked
}

#[test]
fn a_job_sends_every_band_of_every_page_then_ends_once() {
    let (mut target, log) = job(None);
    target.start("photos").expect("start");
    target.page(&marked_page(2480, 3508)).expect("page 1");
    target.page(&marked_page(10, 10)).expect("page 2");
    target.finish().expect("finish");
    target.abort();
    drop(target);
    let dest = a4_600().page_destination();
    assert_eq!(
        *log.borrow(),
        [
            Call::Open,
            Call::StartDoc("photos".to_owned()),
            Call::StartPage,
            Call::Draw(dest, band(0, 1691, -100, 3382), 0, 1691 * 9920),
            Call::Draw(dest, band(1691, 1691, 3282, 3382), 185, 1691 * 9920),
            Call::Draw(dest, band(3382, 126, 6664, 252), 119, 126 * 9920),
            Call::EndPage,
            Call::StartPage,
            Call::Draw(dest, band(0, 10, -100, 7016), 0, 400),
            Call::EndPage,
            Call::EndDoc,
            Call::Close,
        ]
    );
}

#[test]
fn an_error_in_a_page_aborts_the_job_and_nothing_follows() {
    for fail in ["start_page", "draw", "end_page"] {
        let (mut target, log) = job(Some(fail));
        target.start("photos").expect("start");
        let page = page(10, 10);
        assert!(matches!(target.page(&page), Err(PrintError::Gdi { .. })), "{fail}");
        assert_eq!(target.page(&page), Err(PrintError::NotOpen), "{fail}");
        assert_eq!(target.finish(), Err(PrintError::NotOpen), "{fail}");
        drop(target);
        let calls = log.borrow();
        assert_eq!(&calls[calls.len() - 2..], [Call::AbortDoc, Call::Close], "{fail}");
        assert_eq!(calls.iter().filter(|&c| *c == Call::AbortDoc).count(), 1, "{fail}");
        assert!(!calls.contains(&Call::EndDoc), "{fail}");
    }
}

#[test]
fn a_page_turned_against_the_paper_is_refused() {
    let portrait = a4_600();
    let landscape = DeviceGeometry {
        page_width: 7016,
        page_height: 4961,
        ..portrait
    };
    for (width, height, on_portrait, on_landscape) in
        [(100, 141, true, false), (141, 100, false, true), (100, 100, true, true)]
    {
        assert_eq!(portrait.orientation_matches(width, height), on_portrait);
        assert_eq!(landscape.orientation_matches(width, height), on_landscape);
    }

    let (mut target, log) = job(None);
    target.start("photos").expect("start");
    assert!(matches!(target.page(&page(100, 50)), Err(PrintError::BadPage(_))));
    assert_eq!(log.borrow()[2..], [Call::AbortDoc, Call::Close]);
}

#[test]
fn a_disposed_page_aborts_the_job() {
    let (mut target, log) = job(None);
    target.start("photos").expect("start");
    let mut disposed = page(10, 10);
    disposed.dispose();
    assert!(matches!(target.page(&disposed), Err(PrintError::BadPage(_))));
    assert_eq!(log.borrow()[2..], [Call::AbortDoc, Call::Close]);
}

#[test]
fn a_failed_end_of_document_aborts_it() {
    let (mut target, log) = job(Some("end_doc"));
    target.start("photos").expect("start");
    assert!(target.finish().is_err());
    drop(target);
    assert_eq!(log.borrow()[2..], [Call::EndDoc, Call::AbortDoc, Call::Close]);
}

#[test]
fn a_failed_start_leaves_nothing_to_abort() {
    for (fail, expected) in [
        ("open", vec![Call::Open]),
        (
            "start_doc",
            vec![Call::Open, Call::StartDoc("photos".to_owned()), Call::Close],
        ),
    ] {
        let (mut target, log) = job(Some(fail));
        assert!(target.start("photos").is_err(), "{fail}");
        assert_eq!(target.start("photos"), Err(PrintError::NotOpen), "{fail}");
        drop(target);
        assert_eq!(*log.borrow(), expected, "{fail}");
    }
}

#[test]
fn dropping_an_open_job_aborts_it_once() {
    let (mut target, log) = job(None);
    target.start("photos").expect("start");
    drop(target);
    assert_eq!(log.borrow()[2..], [Call::AbortDoc, Call::Close]);

    let (mut target, log) = job(None);
    target.start("photos").expect("start");
    target.abort();
    target.abort();
    drop(target);
    assert_eq!(log.borrow()[2..], [Call::AbortDoc, Call::Close]);
}

#[test]
fn an_existing_output_file_is_never_written_over() {
    let root = TempRoot::new("print-exists");
    let path = root.join("page.pdf");
    std::fs::write(&path, b"keep").expect("write");
    let (target, log) = job(None);
    let mut target = target.with_output_file(&path);
    assert_eq!(target.start("photos"), Err(PrintError::OutputExists(path.clone())));
    assert!(log.borrow().is_empty());
    assert_eq!(std::fs::read(&path).expect("read"), b"keep");
}

/// Blocks on change notifications of `folder` until `done`; the timeout only guards against a hang.
fn wait_in_folder(folder: &Path, done: impl Fn() -> bool) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
        FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    };
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
    // SAFETY: `wide` is NUL terminated and outlives the call.
    let watch = unsafe { FindFirstChangeNotificationW(PCWSTR(wide.as_ptr()), false, filter) }.expect("watch");
    // The check comes after the watch exists and after each re-arm, so no change is missed.
    let mut finished = done();
    while !finished {
        // SAFETY: `watch` is the live handle created above.
        if unsafe { WaitForSingleObject(watch, 60_000) } != WAIT_OBJECT_0 {
            break;
        }
        // SAFETY: as above.
        unsafe { FindNextChangeNotification(watch) }.expect("re-arm");
        finished = done();
    }
    // SAFETY: closed once; not used afterwards.
    unsafe { FindCloseChangeNotification(watch) }.expect("close");
    finished
}

#[test]
#[ignore = "native: Microsoft Print to PDF"]
fn a_job_printed_to_pdf_writes_the_file() {
    let root = TempRoot::new("print-pdf");
    let path = root.join("page.pdf");
    let mut white = page(620, 877);
    white.bytes_mut().expect("pixels").fill(255);
    let mut target = GdiPrintTarget::new(choice("Microsoft Print to PDF")).with_output_file(&path);
    target.start("PhotoReviewRs test").expect("start");
    target.page(&white).expect("page");
    target.finish().expect("finish");
    // The spooler writes the file after `EndDoc` has returned.
    let complete = || {
        std::fs::read(&path).is_ok_and(|bytes| {
            bytes.starts_with(b"%PDF")
                && bytes[bytes.len().saturating_sub(32)..]
                    .windows(5)
                    .any(|w| w == b"%%EOF")
        })
    };
    assert!(wait_in_folder(root.path(), complete), "no finished PDF");
}
