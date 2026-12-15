# BACKLOG tổng hợp từ docs/reviews/

Gộp mọi phát hiện của các báo cáo review (`autopilot`, `dialogs-base`, `native-dialog`, `render-painter`, `settings-ui`, `startup`, `test-quality`, `invariants`, `invariants-storage`, `main-window-input-overlay-viewing`, `w9-contracts`, `pr-164`, `pr-203`, `recovery-flow`, `host-dispatcher`, `recycle-policy`). Các báo cáo nguồn và prompt Codex chi tiết đã bị xoá khỏi cây; git history giữ chúng. Mã phát hiện = tên báo cáo + số trong báo cáo (ví dụ `startup H1`). Quyết định sản phẩm nằm ở `docs/PROPOSED-DECISIONS.md` (hàng `P-nn`). Mọi mục gốc là suy luận từ mã; cột trạng thái dưới đây là kết quả kiểm lại trên `master`.

Quy tắc giao việc (mọi mục còn mở): phạm vi file được phép ghi rõ; test đỏ trước; kiểm theo từng package (`cargo fmt -p <pkg> --check`, `cargo clippy -p <pkg> --all-targets --locked -- -D warnings`, `cargo test -p <pkg> --locked`); không chạy mutation trên mã glue/FFI; không che test đỏ bằng `#[ignore = "BUG"]`; G1/G7/G9 có thể chạm cùng call path nên giao tuần tự; không chạy `--include-ignored` đại trà (AGENTS.md cấm sweep/empty Recycle Bin thật).

## 1. Bảng xếp hạng (mức độ, rủi ro dữ liệu/ổn định)

Rủi ro: **D** = có thể mất/sai dữ liệu người dùng, **C** = crash/treo/panic trên luồng UI, **B** = hành vi sai so với C#, **T** = chỉ test/công cụ/tài liệu.

| # | Nhóm | Mã phát hiện | Mức | Rủi ro | Đơn vị chủ | Loại |
|---|---|---|---|---|---|---|
| 1 | G1 Main window: `RefCell` giữ qua hộp thoại modal / controller | b4 H1, b4 H2 | cao | C | W8-13h, 13i, 14a..14g | sửa mã |
| 2 | G2 Zoom do con trỏ/phím không tới presenter/HUD | b4 H3 | cao | B | W8-13i, 14a, 16f | sửa mã |
| 3 | G3 Recovery hiển thị sai thời gian (~1601 năm) | startup H1, startup L1, startup L6 | cao | B | W8-09b (`shell_startup/locale`) | sửa mã |
| 4 | G4 Settings > General mất View mode/Instance mode khi Save | settings-ui H1 | cao | D (cấu hình) | W8-19a..19i | sửa mã |
| 5 | G5 File action: executor panic sau khi file đã đi mất | invariants M3 | trung bình | D | W8-07d | sửa mã |
| 6 | G6 Dọn trùng lặp không kiểm lại bản giữ lại, không Undo | invariants M1 (+Q3) | trung bình | D | W8-07f | quyết định -> sửa mã |
| 7 | G7 Dialog service không chuyển prompt; Recovery không biết cài đặt xoá vĩnh viễn; cổng lazy | startup M1, M2, M3, L3, L4; dialogs-base M1, L1, L2; w9-contracts M1 | trung bình | B/C | W8-17a..17c, 18a..18c, 09b | sửa mã |
| 8 | G8 `OpenInDefaultEditor => todo!()` đi tới được | b4 M1 | trung bình | C | W8-14a..14e | quyết định -> sửa mã |
| 9 | G9 Settings > Files thiếu FEAT-EXTERNAL-EDITORS; texts tiếng Anh; re-entrancy `EN_CHANGE`/`Ref` | settings-ui M1, M2, M3, L1, L2, L3, L4 | trung bình | B | W8-19a..19i, W9-E4 | sửa mã |
| 10 | G10 Render: surface không còn target nhưng vẫn vẽ; pop_transform/clip | render-painter M1, L1, L2, L3 | trung bình | C | W8-12b..12i, 18l..18n | sửa mã |
| 11 | G11 Native dialog: callback chạy khi unwind, tooltip, font, focus | native-dialog M3, L1..L5 | trung bình | C | W8-18h..18k | sửa mã |
| 12 | G12 Ghi journal/Undo/cổng (hardening INV) | invariants L1, L2, L5, L6, L7, L8 | thấp | D | W3-01..06, W8-06e | sửa mã + test |
| 13 | G13 Shell startup (#164): báo cáo lỗi, forwarded-open, StartupTask | pr-164 L1, L5, L6; startup L5 | thấp | C | W8-17a..17c | sửa mã |
| 14 | G14 Main window nhỏ: `UiLocalPoster`, timer, prefetch thread, `FrameLog`, `WM_CONTEXTMENU` | b4 L1..L5 | thấp | C/B | W8-13g..16i | sửa mã |
| 15 | G15 Registry/composition: vòng `Arc`, lỗi tạm bị lưu `OnceLock`, `percent_one_decimal` | startup L2, L3, L6 | thấp | C | W8-09b | sửa mã |
| 16 | G16 Công cụ autopilot: `claim.sh`, `codex-lib.py`, pipeline | autopilot H1, M1..M7, L1..L11 | cao (H1) | T | tools/autopilot | sửa mã (script) |
| 17 | G17 CI không chạy test `#[ignore]`; ignore stale; test pass giả | test-quality M1..M4, L1..L3; native-dialog M1, M2, L6; settings-ui L5; b4 M2; pr-203 M1, L2 | trung bình | T | nhiều | thêm test |
| 18 | G18 Golden/test của #164 không so sánh; `dpi.rs` không test; forwarded-open | pr-164 M1, M2, M3, L2, L3, L4 | trung bình | T | W8-17a..17b | thêm test; còn P-170 (G18) |
| 19 | G19 Test INV còn thiếu (mất cache journal, composition gate, dọn trùng lặp) | invariants §5, M1..M3, L1..L8 | trung bình | D | W3, W8-06e/07d/07f | thêm test |
| 20 | G20 Test Rename/StalePreview/Wave 9 chưa có | test-strengthening-plan (tp-pr-core, tp-pr-app) | trung bình | D | W9-R1..R11, W8-06c | thêm test |
| 21 | G21 Contract W9 lỗi thời sau #182 | w9-contracts H1, L6..L10 | cao (H1) | T | contracts/W9-* | tài liệu ĐÃ ĐÓNG (G21) |
| 22 | G22 PARITY/PR evidence mâu thuẫn | pr-164 M4; pr-203 M2 | trung bình | T | docs/PARITY.md | tài liệu |
| 23 | G23 Chú thích/`DIVERGENCE` lạc hậu | test-quality L1; w9-contracts L8; settings-ui L5 | thấp | T | nhiều | tài liệu |
| 25 | G25 Retry Recycle xoá nhầm file thay thế sau Prepared | invariants H1 (tái kiểm #212) | cao | D | W3-06; W8-18v gọi UI | ĐÃ ĐÓNG 2026-10-31: sửa ở PR #448 (FIX-H1), PARITY F-18 ghi DIVERGENCE |
| 24 | G24 Cần quyết định sản phẩm | invariants Q1, Q2, Q3; w9-contracts M2..M5, L11; b4 M1; pr-203 M2; test-quality M1 | n/a | n/a | lead | quyết định |
| 26 | G26 Writer cache cũ rename sau writer mới | invariants-storage M1 | trung bình | B/T | W4-14c, W4-08a | sửa mã + test, cần ADR parity |
| 27 | G27 Backup config newer lỗi nhưng vẫn downgrade, mất field chưa biết | invariants-storage M2 | trung bình | D (config) | W2-03 | cần quyết định sản phẩm |
| 28 | G28 Log short-write rồi retry lỗi làm lặp/dính dòng | invariants-storage L1 | thấp | T | W2-16 | thêm test + hardening log |
| 29 | G29 Cache read cấp phát toàn file trước kiểm header/length; phân loại I/O OOM | invariants-storage M3 | trung bình | C/B | W4-08b, W4-14c | sửa mã + test; kiểm kích thước đã đóng ở #474, còn phân loại `OutOfMemory` lúc đọc là P-150 (G29) |
| 30 | G30 Kiểm output của lần registry read thứ hai | recycle-policy M1 | trung bình | D/B | W6-02b | ĐÃ ĐÓNG: sửa ở PR #532 (G30) |
| 31 | G31 Nối restore verb helper vào adapter | recycle-policy L1 | thấp | B/T | W6-02d/e | tích hợp hoặc ADR, giữ Partial; helper vẫn chưa nối, quyết định ở P-160 (G31) |

Thứ tự đề xuất cho phần còn mở: dữ liệu (G26, G27) trước, rồi G10, G11, G9; test (G17..G20) song song vì không xung đột file; G16 độc lập; tài liệu (G22, G23) cuối cùng (chạm PARITY, gộp theo hàng).

## 2. Chi tiết theo nhóm

Trạng thái mỗi nhóm trên `master` (kiểm lại 2026-11-03 và 2026-11-11).

### G1 sửa mã (cao): `RefCell<MainViewModel>` và `viewer.borrow_mut()` giữ qua OS/controller
Đã sửa trên master (b4 H1 bởi P-69/#544, H2 bởi `SharedViewerAdapter`, pr-203 M2 xanh 2026-11-01); chỉ test native ignored canh H1. Quy tắc: không giữ `borrow_mut` của view model qua hộp thoại modal hoặc lời gọi OS.

### G2 sửa mã (cao): zoom từ con trỏ/phím không tới presenter/HUD
H3 (1) presenter/zoom-detail đã sửa; H3 (2) HUD refresh xong bởi P-310 (mức view-model; chưa kiểm native).

### G3 sửa mã (cao): thời gian Recovery
L6 (percent text) là P-92 A, PR #627 đã merge; H1/L1 chưa kiểm lại (ST-BACKLOG-NOW).

### G4 sửa mã (cao): Settings > General
Đã sửa (`collect` đọc combo View/Instance); đóng.

### G5 sửa mã (trung bình): executor panic
Đóng (#462); text "outcome unknown" là P-330, CLOSED 2026-11-06 (C# #539 `5e5a9ce5`, Rust #671).

### G6 (trung bình): dọn trùng lặp (Q3 đã chốt ở P-52)
Đóng (D2, #610); kiểm trước cho keeper bị sửa được giữ như bản thêm chỉ có ở Rust bởi P-191.

### G7 sửa mã (trung bình): chuyển prompt, cổng lazy, cài đặt xoá vĩnh viễn
startup M2, M3, L4 và dialogs-base M1 đóng; startup M1 = P-340 và dialogs-base L1/L2 = P-341 xong.

### G8 (trung bình): `OpenInDefaultEditor => todo!()` (b4 M1)
Đóng.

### G9 sửa mã (trung bình): Settings pages
M1 sửa trong mã (W9-E4) với 7 test; M2 sửa (#536); L1 sửa; M3/L4 = P-320 xong; L3 = P-322 xong; L2 = P-321 (PR #628 đã merge).

### G10 sửa mã: render/painter
M1 = P-311 (CLOSED 2026-11-06, phương án A: giữ Rust giống C#); L1 = P-312, L2 và L3 = P-313 xong.

### G11 sửa mã: native dialog
M3, L3, L4 đóng bởi #539 (P-67); L1, L2, L5 giữ như parity C# có chủ ý, không có tác động quan sát được. host-dispatcher M1 (filtered message giữ pending panic qua WM_QUIT) thuộc nhóm này; C# cùng khoảng hở, thay đổi cần quyết định parity/ADR.

### G12 sửa mã + test (thấp): hardening INV
L1 (P-71 C), L2, L5, L6, L7, L8 đóng hoặc khoá bằng test; L3 và L4 giữ với Q2 và test native hai ổ; L8 thành P-331 (CLOSED 2026-11-06: Rust PR #630 và #671, C# #540 `f57061ef`).

### G13 sửa mã (thấp): shell startup (#164)
pr-164 L1, L5 đóng; L6 = P-343 và startup L5 = P-342 xong.

### G14 (thấp): main window nhỏ, G15 (thấp): registry
G14: L1, L2, L5 đóng; L3 = P-74 C xong (PR #625); L4 = P-301 xong (PR #632, lệch C# `AutoFlush`); spawn-error log = P-300 xong. G15: L2, L3 đóng; L6 (percent text) = P-92 A, PR #627 đã merge.

### G16 sửa mã (script): autopilot
H1, M1..M3, L3, L7..L9 sửa; M4 gc = P-89 A xong, L1 = P-88 A xong, L2 = P-360 B, L6 = P-361 B (giữ và ghi tài liệu). Còn mở: L5, L10, L11 (chưa kiểm lại).

### G17 thêm test: CI/ignore/pass giả
M2 và M3 đóng, M4 một phần. M1 (CI coverage): P-86 A (thử WIC trong nightly) xong (7 đêm xanh, PR #700), P-370 (quy tắc prefix lý do) xong, P-372..P-374 xong; P-371 DEFERRED, chưa làm; chủ theo từng họ cho các test ignored là đề xuất chưa xác nhận. recovery-flow M1 (test `result_for_a_cleared_row_still_counts_progress` không so check theo Id sau dismiss, chủ W8-10g) thuộc nhóm này.

### G18 thêm test: #164
M1..M3 đóng; L2..L4 đã có test mới; nhánh spawn-failure (P-170) xong (PR #635).

### G19 thêm test: INV
Mọi M1..M3, L1, L2, L4, L5, L7, L8, H1 đã có test trên master; L3 và L6 cần quyết định sản phẩm; không còn test nào để thêm.

### G20 thêm test: Rename / StalePreview
115/115 tên test C# Rename đã có bản Rust.

### G21 tài liệu: contract W9 (đã sửa một phần trong #207/#216)
Đóng.

### G22 tài liệu: PARITY và bằng chứng PR
Đóng (hàng X-startup đã `Ported`, X-main-window-frame có chú thích); thân PR #164 sửa trên GitHub bởi lead (P-362), không có gì trong repo.

### G23 tài liệu (thấp): chú thích lạc hậu
Đóng: P-363 và P-365 xong (PR #623), P-364 đã xong bởi #617.

### G24 quyết định sản phẩm: ĐÃ CHỐT 2026-10-23 theo đề xuất (P-52 trong `docs/PROPOSED-DECISIONS.md`)
Q1 giữ Fast; Q2 giữ cờ Shell + cảnh báo chờ 10 s; Q3 kiểm lại danh tính (mở khoá G6), chưa Undo nhóm; Q4 no-op có thông báo (mở khoá G8); Q5 `PathKeyMap` ở W9-R1; Q6 R11/R9/E4 như bảng; Q7 job `native` hằng đêm, chưa chặn PR; Q8 xác minh `pr_l10n::tr` (module `tr` ở `lib.rs:12`).

| Mã | Câu hỏi | Phương án gợi ý | Ghi chú |
|---|---|---|---|
| Q1 invariants M2 | Đổi mặc định `JournalDurability` sang `PowerLossSafe`? | Giữ Fast (parity C#, ADR 0007) hoặc đổi, thêm một fsync mỗi action | Cần ADR; G19 khoá hành vi hiện tại |
| Q2 invariants L3 | Thêm `FOF_NOERRORUI`/hộp thoại có chủ cho Recycle? | Giữ như C# hoặc thêm cờ + báo lỗi bằng UI của app (Different row) | Cổng INV-4 treo khi hộp thoại ẩn |
| Q3 invariants M1 | Dọn trùng lặp có vào Undo/journal nhóm? | (a) kiểm lại danh tính rồi recycle (G6), (b) thêm Undo nhóm (lệch C#) | G6 chờ chọn |
| Q4 b4 M1 | `OpenInDefaultEditor` làm gì trước khi W9-E xong? | no-op có thông báo (G8) hoặc chờ W9-E | |
| Q5 w9-contracts M2 | Kiểu map đường dẫn không phân biệt hoa thường dùng chung | một `PathKeyMap`/chuẩn hoá khoá ở R1 | chặn R2..R8 |
| Q6 w9-contracts M3, M4, M5 | `RenamePromptDialog` thiếu thành viên R11; ai sở hữu bộ bất biến fault-injection nhận biết hoa thường; `load_editor`/`apply_editor` lệch C# | giao đơn vị cụ thể | |
| Q7 test-quality M1 | CI có chạy test native `--include-ignored` trên Windows job riêng? | job `native` nightly hoặc theo nhãn PR | nhiều test hiện không chạy |
| Q8 w9-contracts L11 | Giả định "khoá catalog sinh accessor `tr::`" của E8/E9 | xác nhận hoặc đổi tên | |

### G25 sửa mã + test (cao, dữ liệu): retry nhóm Recycle sau Prepared
Đóng (PR #448): re-stat từng member Recycle trước mutation, lệch size/mtime => Failed `SourceChanged`; ADR ghi re-stat chỉ thu hẹp khoảng race.

### G26: publication của hai persist worker (trung bình)
Sửa ở #474 (DV-9); thêm một test cổng newer-claim. Khác biệt an toàn so với C# cần ADR/Different.

### G27: newer-config backup (trung bình, cần quyết định)
Kiểm lại báo cáo là đã sửa bởi P-66 phương án A (PR #530, [ADR](../adr/ADR-D-2026-11-03-settings-backup-failure.md)); lead giữ đây là quyết định của owner nên chưa đánh dấu đóng.

### G28: log ghi dở (thấp)
Đã thêm test seam; trùng lặp qua các lần drain là P-140: CLOSED 2026-11-06, phương án B (giữ best-effort).

### G29: kiểm cache trước allocation/read toàn bộ (trung bình)
Kiểm kích thước đã sửa ở #474; phân loại `OutOfMemory` lúc đọc = P-150 A xong (PR #631, lệch C#).

## 3. Quyết định liên quan còn mở cho owner hoặc bị chặn

- P-371 (DEFERRED).
- G16 L5, L10, L11; chủ theo từng họ cho test ignored (đề xuất chưa xác nhận); G27 (giữ là quyết định của owner).
- Settings glue D-10 (767/846 định danh chưa chạy mutation), phần còn lại của `physical.rs`, các mục bị owner chặn (chạy có người ngồi máy, corpus RAW, review release).
- P-402 (`wic/cache_image` 679:13/680:13 giữ mở) và P-403 (`wic/interop.rs`, `recycle_bin*.rs` ngoài cổng mutation) do owner ghim, không mở lại.
- Hành động của owner: loại thư mục `target-*` khỏi Windows Defender và đo ảnh hưởng lên đợt mutation/test; đây là cài đặt hệ thống mà agent không được đổi, mức lợi chưa đo.
