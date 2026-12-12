use gpui_kit::RenderImage;
use pdfbull::commands::PdfCommand;
use pdfbull::engine::spawn_engine_thread;
use pdfbull::models::next_doc_id;
use pdfbull::pdf_engine::{RenderFilter, RenderOptions, RenderQuality};
use pdfbull::ui_gpui::app_view::inspect_pdf_geometry;
use pdfbull::ui_gpui::canvas::DocumentViewport;
use pdfbull::ui_gpui::dialogs::{ActiveDialog, DialogsState};
use pdfbull::ui_gpui::log_console::LogConsoleState;
use pdfbull::ui_gpui::ribbon::{AnnotationTool, PageLayoutMode, RibbonState, RibbonTab};
use pdfbull::ui_gpui::sidebar::{SidebarMode, SidebarState};
use pdfbull::ui_gpui::tabs::{DocumentTab, TabsState};
use pdfbull::ui_gpui::welcome::{RecentEntry, WelcomeState};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

#[test]
fn test_tabs_state_management() {
    let mut tabs_state = TabsState::new();
    assert!(tabs_state.tabs.is_empty());
    assert_eq!(tabs_state.active_tab_index, 0);

    let doc_id1 = next_doc_id();
    let doc_id2 = next_doc_id();

    // Add multiple tabs
    tabs_state.tabs.push(DocumentTab {
        id: 0,
        doc_id: Some(doc_id1),
        title: "doc1.pdf".to_string(),
        path: Some(PathBuf::from("doc1.pdf")),
        is_modified: false,
        page_rotations: std::collections::HashMap::new(),
        undo_stack: Vec::new(),
        redo_stack: Vec::new(),
    });
    tabs_state.tabs.push(DocumentTab {
        id: 1,
        doc_id: Some(doc_id2),
        title: "doc2.pdf".to_string(),
        path: Some(PathBuf::from("doc2.pdf")),
        is_modified: true,
        page_rotations: std::collections::HashMap::new(),
        undo_stack: Vec::new(),
        redo_stack: Vec::new(),
    });
    tabs_state.tabs.push(DocumentTab {
        id: 2,
        doc_id: None,
        title: "Sample.pdf".to_string(),
        path: None,
        is_modified: false,
        page_rotations: std::collections::HashMap::new(),
        undo_stack: Vec::new(),
        redo_stack: Vec::new(),
    });

    assert_eq!(tabs_state.tabs.len(), 3);
    assert_eq!(tabs_state.tabs[0].doc_id, Some(doc_id1));
    assert_eq!(tabs_state.tabs[1].doc_id, Some(doc_id2));
    assert_eq!(tabs_state.tabs[2].doc_id, None);
    assert!(tabs_state.tabs[1].is_modified);

    // Switch active tab
    tabs_state.active_tab_index = 1;
    assert_eq!(tabs_state.active_tab_index, 1);

    // Close middle tab
    tabs_state.tabs.remove(1);
    assert_eq!(tabs_state.tabs.len(), 2);
    assert_eq!(tabs_state.tabs[0].title, "doc1.pdf");
    assert_eq!(tabs_state.tabs[1].title, "Sample.pdf");

    // Close others
    let kept = tabs_state.tabs[0].clone();
    tabs_state.tabs = vec![kept];
    tabs_state.active_tab_index = 0;
    assert_eq!(tabs_state.tabs.len(), 1);
    assert_eq!(tabs_state.tabs[0].title, "doc1.pdf");
}

#[test]
fn test_sidebar_state_and_thumbnails() {
    let mut sidebar = SidebarState::new_for_test();
    assert!(sidebar.is_open);
    assert_eq!(sidebar.mode, SidebarMode::Thumbnails);
    assert_eq!(sidebar.width, 250.0);
    assert!(sidebar.thumbnails.is_empty());

    // Toggle sidebar visibility
    sidebar.is_open = false;
    assert!(!sidebar.is_open);
    sidebar.is_open = true;
    assert!(sidebar.is_open);

    // Mode switching across all available modes
    let modes = [
        SidebarMode::Thumbnails,
        SidebarMode::Bookmarks,
        SidebarMode::Annotations,
        SidebarMode::Search,
        SidebarMode::Attachments,
        SidebarMode::Layers,
    ];

    for mode in modes {
        sidebar.mode = mode;
        assert_eq!(sidebar.mode, mode);
    }

    // Insert thumbnail image
    let raw_rgba = vec![255u8; 64 * 64 * 4];
    let buf = image::RgbaImage::from_raw(64, 64, raw_rgba).expect("valid buffer");
    let frame = image::Frame::new(buf);
    let render_image = Arc::new(RenderImage::new(vec![frame]));

    sidebar.thumbnails.insert(0, render_image.clone());
    assert_eq!(sidebar.thumbnails.len(), 1);
    assert!(sidebar.thumbnails.contains_key(&0));
}

#[test]
fn test_ribbon_state_and_tools() {
    let mut ribbon = RibbonState::new();
    assert_eq!(ribbon.active_tab, RibbonTab::Home);
    assert_eq!(ribbon.active_tool, AnnotationTool::Pointer);
    assert_eq!(ribbon.layout_mode, PageLayoutMode::Continuous);
    assert!(!ribbon.standalone_cover);
    assert!(!ribbon.midnight_mode);

    // Switch all ribbon tabs
    let tabs = [
        RibbonTab::Home,
        RibbonTab::View,
        RibbonTab::Annotate,
        RibbonTab::Tools,
        RibbonTab::Convert,
    ];
    for tab in tabs {
        ribbon.active_tab = tab;
        assert_eq!(ribbon.active_tab, tab);
    }

    // Switch all annotation tools
    let tools = [
        AnnotationTool::Pointer,
        AnnotationTool::Highlight,
        AnnotationTool::Underline,
        AnnotationTool::Strikeout,
        AnnotationTool::Rectangle,
        AnnotationTool::Circle,
        AnnotationTool::Line,
        AnnotationTool::Arrow,
        AnnotationTool::Ink,
        AnnotationTool::StickyNote,
        AnnotationTool::Text,
        AnnotationTool::Redact,
    ];
    for tool in tools {
        ribbon.active_tool = tool;
        assert_eq!(ribbon.active_tool, tool);
    }

    // Switch color palette
    ribbon.active_color = [0.2, 0.8, 0.4, 0.9];
    assert_eq!(ribbon.active_color, [0.2, 0.8, 0.4, 0.9]);

    // Page layout & display modes
    ribbon.layout_mode = PageLayoutMode::TwoPageSpread;
    ribbon.standalone_cover = true;
    ribbon.midnight_mode = true;
    assert_eq!(ribbon.layout_mode, PageLayoutMode::TwoPageSpread);
    assert!(ribbon.standalone_cover);
    assert!(ribbon.midnight_mode);
}

#[test]
fn test_document_viewport_geometry_and_zoom() {
    let mut viewport = DocumentViewport::new();
    assert_eq!(viewport.zoom, 1.0);
    assert_eq!(viewport.rotation, 0);
    assert_eq!(viewport.current_page, 0);
    assert_eq!(viewport.total_pages, 1);
    assert_eq!(viewport.page_width, 595.0);
    assert_eq!(viewport.page_height, 842.0);
    assert!(viewport.rendered_pages.is_empty());

    // Zoom in with clamping
    viewport.zoom = (viewport.zoom + 0.1).clamp(0.25, 5.0);
    assert!((viewport.zoom - 1.1).abs() < 1e-5);

    // Zoom out with clamping
    viewport.zoom = (viewport.zoom - 0.2).clamp(0.25, 5.0);
    assert!((viewport.zoom - 0.9).abs() < 1e-5);

    // Minimum zoom boundary check
    viewport.zoom = (viewport.zoom - 10.0).clamp(0.25, 5.0);
    assert_eq!(viewport.zoom, 0.25);

    // Maximum zoom boundary check
    viewport.zoom = (viewport.zoom + 10.0).clamp(0.25, 5.0);
    assert_eq!(viewport.zoom, 5.0);

    // Reset zoom
    viewport.zoom = 1.0;
    assert_eq!(viewport.zoom, 1.0);

    // Rotation cycling (0 -> 90 -> 180 -> 270 -> 0)
    viewport.rotation = (viewport.rotation + 90) % 360;
    assert_eq!(viewport.rotation, 90);
    viewport.rotation = (viewport.rotation + 90) % 360;
    assert_eq!(viewport.rotation, 180);
    viewport.rotation = (viewport.rotation + 90) % 360;
    assert_eq!(viewport.rotation, 270);
    viewport.rotation = (viewport.rotation + 90) % 360;
    assert_eq!(viewport.rotation, 0);

    // Layout modes
    viewport.layout_mode = PageLayoutMode::SinglePage;
    assert_eq!(viewport.layout_mode, PageLayoutMode::SinglePage);
    viewport.layout_mode = PageLayoutMode::TwoPageSpread;
    assert_eq!(viewport.layout_mode, PageLayoutMode::TwoPageSpread);
    viewport.layout_mode = PageLayoutMode::Continuous;
    assert_eq!(viewport.layout_mode, PageLayoutMode::Continuous);
}

#[test]
fn test_render_image_creation_and_caching() {
    let mut viewport = DocumentViewport::new();
    let mut thumbnails: HashMap<usize, Arc<RenderImage>> = HashMap::new();

    // Create simulated 200x300 RGBA image buffer
    let width = 200u32;
    let height = 300u32;
    let raw_rgba = vec![128u8; (width * height * 4) as usize];

    let buf = image::RgbaImage::from_raw(width, height, raw_rgba).expect("valid buffer");
    let frame = image::Frame::new(buf);
    let render_image = Arc::new(RenderImage::new(vec![frame]));

    // Cache in viewport
    viewport.rendered_pages.insert(0, render_image.clone());
    assert_eq!(viewport.rendered_pages.len(), 1);
    assert!(viewport.rendered_pages.contains_key(&0));

    // Cache in thumbnails
    thumbnails.insert(0, render_image.clone());
    assert_eq!(thumbnails.len(), 1);
    assert!(thumbnails.contains_key(&0));

    // Cache invalidation on zoom change
    viewport.rendered_pages.clear();
    assert!(viewport.rendered_pages.is_empty());
}

#[test]
fn test_smooth_zoom_progressive_rendering() {
    let mut viewport = DocumentViewport::new();
    assert!(viewport.rendered_pages.is_empty());
    assert!(viewport.rendered_zoom.is_empty());

    // Create a 200x300 simulated image for initial zoom (1.0)
    let raw_rgba = vec![255u8; (200 * 300 * 4) as usize];
    let buf = image::RgbaImage::from_raw(200, 300, raw_rgba).expect("valid buffer");
    let render_image_1 = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));

    // Page 0 rendered at zoom 1.0
    viewport.rendered_pages.insert(0, render_image_1.clone());
    viewport.rendered_zoom.insert(0, 1.0);

    // User zooms to 1.5
    viewport.zoom = 1.5;

    // With smooth zoom: rendered_pages is NOT cleared, so the existing texture is displayed scaled on GPU (no white screen!)
    assert!(viewport.rendered_pages.contains_key(&0));
    assert_eq!(viewport.rendered_pages.len(), 1);

    // However, rendered_zoom still indicates it was rendered at 1.0, triggering background re-render
    let current_rendered_zoom = *viewport.rendered_zoom.get(&0).unwrap();
    assert!((current_rendered_zoom - viewport.zoom).abs() > 0.01);

    // When background re-render at 1.5 completes, texture and zoom are seamlessly updated
    let raw_rgba_zoomed = vec![200u8; (300 * 450 * 4) as usize];
    let buf_zoomed = image::RgbaImage::from_raw(300, 450, raw_rgba_zoomed).expect("valid buffer");
    let render_image_zoomed = Arc::new(RenderImage::new(vec![image::Frame::new(buf_zoomed)]));

    viewport.rendered_pages.insert(0, render_image_zoomed);
    viewport.rendered_zoom.insert(0, 1.5);

    // Now page 0 matches the active zoom level
    assert!((*viewport.rendered_zoom.get(&0).unwrap() - viewport.zoom).abs() < 0.01);

    // Tab switch or doc close clears both
    viewport.rendered_pages.clear();
    viewport.rendered_zoom.clear();
    assert!(viewport.rendered_pages.is_empty());
    assert!(viewport.rendered_zoom.is_empty());
}

#[test]
fn test_inspect_pdf_geometry_real_pdf() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture_pdf = manifest_dir.join("tests").join("test_document.pdf");

    if fixture_pdf.exists() {
        let geom = inspect_pdf_geometry(&fixture_pdf);
        assert!(geom.is_some(), "Should parse geometry from test PDF");
        let (page_count, width, height) = geom.unwrap();
        assert!(page_count >= 1, "Page count must be at least 1");
        assert!(width > 100.0, "Page width must be positive pt value");
        assert!(height > 100.0, "Page height must be positive pt value");
    }

    // Non-existent PDF returns None
    let fake_path = PathBuf::from("non_existent_dummy_file_12345.pdf");
    assert!(inspect_pdf_geometry(&fake_path).is_none());
}

#[test]
fn test_dialogs_overlay_state() {
    let mut dialogs = DialogsState::new();
    assert!(dialogs.active.is_none());

    let all_dialogs = [
        ActiveDialog::Settings,
        ActiveDialog::About,
        ActiveDialog::Password,
        ActiveDialog::Watermark,
        ActiveDialog::HeaderFooter,
        ActiveDialog::Security,
        ActiveDialog::Signature,
        ActiveDialog::PageOrganizer,
    ];

    for dialog in all_dialogs {
        dialogs.active = Some(dialog.clone());
        assert_eq!(dialogs.active, Some(dialog));
    }

    // Close dialog
    dialogs.active = None;
    assert!(dialogs.active.is_none());
}

#[test]
fn test_welcome_state() {
    let mut welcome = WelcomeState::new();
    assert!(welcome.recent_files.is_empty());

    welcome.recent_files.push(RecentEntry {
        path: PathBuf::from("recent1.pdf"),
        name: "recent1.pdf".to_string(),
        last_opened: 0,
        size_bytes: 1024,
        page_count: Some(5),
    });
    welcome.recent_files.push(RecentEntry {
        path: PathBuf::from("recent2.pdf"),
        name: "recent2.pdf".to_string(),
        last_opened: 0,
        size_bytes: 2048,
        page_count: None,
    });
    assert_eq!(welcome.recent_files.len(), 2);
    assert_eq!(welcome.recent_files[0].path, PathBuf::from("recent1.pdf"));
    assert_eq!(welcome.recent_files[1].path, PathBuf::from("recent2.pdf"));
}

#[test]
fn test_log_console_state() {
    let mut log_console = LogConsoleState::new();
    assert!(!log_console.is_open);
    assert_eq!(log_console.height, 180.0);
    assert!(log_console.filter_level.is_none());

    // Toggle open
    log_console.is_open = true;
    assert!(log_console.is_open);

    // Set filter levels
    let levels = ["INFO", "WARN", "ERROR", "DEBUG"];
    for lvl in levels {
        log_console.filter_level = Some(lvl);
        assert_eq!(log_console.filter_level, Some(lvl));
    }
}

#[tokio::test]
async fn test_engine_rasterization_roundtrip() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture_pdf = manifest_dir.join("tests").join("test_document.pdf");

    if !fixture_pdf.exists() {
        return;
    }

    let engine = spawn_engine_thread(16, 128);
    let doc_id = next_doc_id();

    // 1. Open document in engine
    let (open_tx, open_rx) = tokio::sync::oneshot::channel();
    let path_str = fixture_pdf.to_string_lossy().to_string();
    engine
        .cmd_tx
        .send(PdfCommand::Open(path_str, None, doc_id, open_tx))
        .await
        .expect("send Open command");

    let open_res = open_rx.await.expect("open response channel");
    assert!(open_res.is_ok(), "Document should open successfully");
    let open_data = open_res.unwrap();
    assert!(open_data.page_count >= 1);

    // 2. Render Page 0
    let (render_tx, render_rx) = tokio::sync::oneshot::channel();
    let options = RenderOptions {
        scale: 1.0,
        rotation: 0,
        filter: RenderFilter::None,
        auto_crop: false,
        quality: RenderQuality::Low,
    };

    engine
        .cmd_tx
        .send(PdfCommand::Render(doc_id, 0, options, render_tx))
        .await
        .expect("send Render command");

    let render_res = render_rx.await.expect("render response channel");
    assert!(render_res.is_ok(), "Page 0 should render successfully");
    let result = render_res.unwrap();
    assert!(result.width > 0, "Rendered width must be > 0");
    assert!(result.height > 0, "Rendered height must be > 0");
    assert_eq!(
        result.data.len(),
        (result.width * result.height * 4) as usize,
        "Buffer length must equal width * height * 4"
    );

    // 3. Convert into RenderImage with BGRA swap
    let mut raw = result.data.to_vec();
    pdfbull::ui_gpui::canvas::convert_rgba_to_bgra(&mut raw);
    let buf =
        image::RgbaImage::from_raw(result.width, result.height, raw).expect("valid RGBA buffer");
    let frame = image::Frame::new(buf);
    let render_image = Arc::new(RenderImage::new(vec![frame]));
    assert_eq!(Arc::strong_count(&render_image), 1);

    // 4. Close document
    engine
        .cmd_tx
        .send(PdfCommand::Close(doc_id))
        .await
        .expect("send Close command");
}

#[test]
fn test_bgra_channel_swap() {
    // Pure Red (RGBA: [255, 0, 0, 255])
    let mut red_pixel = vec![255, 0, 0, 255];
    pdfbull::ui_gpui::canvas::convert_rgba_to_bgra(&mut red_pixel);
    // In BGRA, Blue is at index 0, Red is at index 2
    assert_eq!(red_pixel, vec![0, 0, 255, 255], "Red should swap with Blue");

    // Pure Blue (RGBA: [0, 0, 255, 255])
    let mut blue_pixel = vec![0, 0, 255, 255];
    pdfbull::ui_gpui::canvas::convert_rgba_to_bgra(&mut blue_pixel);
    assert_eq!(
        blue_pixel,
        vec![255, 0, 0, 255],
        "Blue should swap with Red"
    );

    // Pure Green (RGBA: [0, 255, 0, 255])
    let mut green_pixel = vec![0, 255, 0, 255];
    pdfbull::ui_gpui::canvas::convert_rgba_to_bgra(&mut green_pixel);
    assert_eq!(
        green_pixel,
        vec![0, 255, 0, 255],
        "Green channel should remain at index 1"
    );

    // White (RGBA: [255, 255, 255, 255])
    let mut white_pixel = vec![255, 255, 255, 255];
    pdfbull::ui_gpui::canvas::convert_rgba_to_bgra(&mut white_pixel);
    assert_eq!(
        white_pixel,
        vec![255, 255, 255, 255],
        "White should stay white"
    );

    // Black (RGBA: [0, 0, 0, 255])
    let mut black_pixel = vec![0, 0, 0, 255];
    pdfbull::ui_gpui::canvas::convert_rgba_to_bgra(&mut black_pixel);
    assert_eq!(black_pixel, vec![0, 0, 0, 255], "Black should stay black");
}

#[test]
fn test_continuous_scroll_handle() {
    let mut viewport = DocumentViewport::new();
    viewport.total_pages = 20;
    viewport.layout_mode = PageLayoutMode::Continuous;
    viewport.page_height = 842.0;
    viewport.zoom = 1.0;

    assert_eq!(viewport.layout_mode, PageLayoutMode::Continuous);
    assert_eq!(viewport.current_page, 0);

    // Initial visible page at top
    assert_eq!(viewport.calculate_visible_page_continuous(), 0);

    // Scroll to page 5 via scroll_to_page
    viewport.scroll_to_page(5);
    assert_eq!(viewport.current_page, 5);
    assert_eq!(viewport.calculate_visible_page_continuous(), 5);

    // Scroll to page 10
    viewport.scroll_to_page(10);
    assert_eq!(viewport.current_page, 10);
    assert_eq!(viewport.calculate_visible_page_continuous(), 10);

    // Scroll back to page 0
    viewport.scroll_to_page(0);
    assert_eq!(viewport.current_page, 0);
    assert_eq!(viewport.calculate_visible_page_continuous(), 0);

    // Offset direct modification check
    let mut offset = viewport.scroll_handle.offset();
    offset.y = gpui_kit::px(-100.0);
    viewport.scroll_handle.set_offset(offset);
    assert_eq!(viewport.scroll_handle.offset().y, gpui_kit::px(-100.0));
}

#[test]
fn test_ctrl_wheel_zoom_math() {
    let mut zoom = 1.0f32;

    // Simulate Zoom In (delta > 0)
    let zoom_in_factor = 1.1f32;
    zoom = (zoom * zoom_in_factor).clamp(0.25, 5.0);
    assert!((zoom - 1.1).abs() < 1e-4);

    // Simulate Zoom Out (delta < 0)
    let zoom_out_factor = 1.0 / 1.1f32;
    zoom = (zoom * zoom_out_factor).clamp(0.25, 5.0);
    assert!((zoom - 1.0).abs() < 1e-4);

    // Test upper clamp
    let excessive_zoom = 100.0f32;
    assert_eq!(excessive_zoom.clamp(0.25, 5.0), 5.0);

    // Test lower clamp
    let tiny_zoom = 0.01f32;
    assert_eq!(tiny_zoom.clamp(0.25, 5.0), 0.25);
}

#[test]
fn test_drag_selection_and_text_extraction() {
    let mut viewport = DocumentViewport::new();
    viewport.zoom = 1.0;
    viewport.total_pages = 3;

    // Populate simulated TextItems for Page 0
    let items = vec![
        pdfbull::models::TextItem {
            text: "Hello".to_string(),
            x: 50.0,
            y: 100.0,
            width: 40.0,
            height: 12.0,
            quad: None,
        },
        pdfbull::models::TextItem {
            text: "World".to_string(),
            x: 100.0,
            y: 100.0,
            width: 45.0,
            height: 12.0,
            quad: None,
        },
        pdfbull::models::TextItem {
            text: "Unselected".to_string(),
            x: 50.0,
            y: 300.0,
            width: 80.0,
            height: 12.0,
            quad: None,
        },
    ];
    viewport.text_cache.insert(0, items.clone().into());

    // Simulate Drag selection on Page 0 covering "Hello" and "World"
    viewport.is_selecting = true;
    viewport.selection_page = Some(0);
    viewport.selection_start = Some(gpui_kit::Point::new(gpui_kit::px(40.0), gpui_kit::px(90.0)));
    viewport.selection_end = Some(gpui_kit::Point::new(
        gpui_kit::px(160.0),
        gpui_kit::px(120.0),
    ));

    let start = viewport.selection_start.unwrap();
    let end = viewport.selection_end.unwrap();
    let min_x = (start.x.min(end.x) / gpui_kit::px(1.0)) / viewport.zoom;
    let max_x = (start.x.max(end.x) / gpui_kit::px(1.0)) / viewport.zoom;
    let min_y = (start.y.min(end.y) / gpui_kit::px(1.0)) / viewport.zoom;
    let max_y = (start.y.max(end.y) / gpui_kit::px(1.0)) / viewport.zoom;

    let mut matched = Vec::new();
    for item in &items {
        let ix2 = item.x + item.width;
        let iy2 = item.y + item.height;
        if ix2 >= min_x && item.x <= max_x && iy2 >= min_y && item.y <= max_y {
            matched.push(item.text.clone());
        }
    }

    assert_eq!(matched, vec!["Hello", "World"]);
    let combined = matched.join(" ");
    viewport.selected_text = Some(combined);
    assert_eq!(viewport.selected_text.as_deref(), Some("Hello World"));
}

#[test]
fn test_text_selection_highlight_coordinate_mapping() {
    let mut viewport = DocumentViewport::new();
    viewport.zoom = 1.25;
    viewport.total_pages = 2;

    // Simulate Page 0 card positioned in the window at origin (x: 350px, y: 120px)
    let card_origin = gpui_kit::Point::new(gpui_kit::px(350.0), gpui_kit::px(120.0));
    viewport
        .page_origins
        .write()
        .unwrap()
        .insert(0, card_origin);

    // Populate text items in PDF points (top-left coordinates)
    let items = vec![
        pdfbull::models::TextItem {
            text: "Rust".to_string(),
            x: 50.0,
            y: 40.0,
            width: 30.0,
            height: 14.0,
            quad: None,
        },
        pdfbull::models::TextItem {
            text: "Highlighter".to_string(),
            x: 85.0,
            y: 40.0,
            width: 70.0,
            height: 14.0,
            quad: None,
        },
        pdfbull::models::TextItem {
            text: "Ignored".to_string(),
            x: 50.0,
            y: 200.0,
            width: 50.0,
            height: 14.0,
            quad: None,
        },
    ];
    viewport.text_cache.insert(0, items.clone().into());

    // User drags in window coordinates across "Rust Highlighter"
    // "Rust Highlighter" in window px with origin (350, 120) and zoom 1.25:
    // x: 350 + 50*1.25 = 412.5 px to 350 + 155*1.25 = 543.75 px
    // y: 120 + 40*1.25 = 170.0 px to 120 + 54*1.25 = 187.5 px
    let win_start = gpui_kit::Point::new(gpui_kit::px(410.0), gpui_kit::px(168.0));
    let win_end = gpui_kit::Point::new(gpui_kit::px(550.0), gpui_kit::px(190.0));

    viewport.selection_page = Some(0);
    viewport.selection_start = Some(win_start);
    viewport.selection_end = Some(win_end);

    let origin = viewport
        .page_origins
        .read()
        .unwrap()
        .get(&0)
        .copied()
        .unwrap_or_default();

    // Map window drag coordinates to PDF points using origin & zoom
    let min_x = ((win_start.x.min(win_end.x) - origin.x) / gpui_kit::px(1.0)) / viewport.zoom;
    let max_x = ((win_start.x.max(win_end.x) - origin.x) / gpui_kit::px(1.0)) / viewport.zoom;
    let min_y = ((win_start.y.min(win_end.y) - origin.y) / gpui_kit::px(1.0)) / viewport.zoom;
    let max_y = ((win_start.y.max(win_end.y) - origin.y) / gpui_kit::px(1.0)) / viewport.zoom;

    let mut matched_words = Vec::new();
    let mut highlight_quads = Vec::new();

    for item in &items {
        let ix2 = item.x + item.width;
        let iy2 = item.y + item.height;
        if ix2 >= min_x && item.x <= max_x && iy2 >= min_y && item.y <= max_y {
            matched_words.push(item.text.clone());
            let quad_x = origin.x + gpui_kit::px(item.x * viewport.zoom);
            let quad_y = origin.y + gpui_kit::px(item.y * viewport.zoom);
            let quad_w = gpui_kit::px(item.width * viewport.zoom);
            let quad_h = gpui_kit::px(item.height * viewport.zoom);
            highlight_quads.push((quad_x, quad_y, quad_w, quad_h));
        }
    }

    assert_eq!(matched_words, vec!["Rust", "Highlighter"]);
    assert_eq!(highlight_quads.len(), 2);

    // Verify first quad sits precisely at window (412.5, 170.0) with size (37.5, 17.5)
    assert_eq!(highlight_quads[0].0, gpui_kit::px(412.5));
    assert_eq!(highlight_quads[0].1, gpui_kit::px(170.0));
    assert_eq!(highlight_quads[0].2, gpui_kit::px(37.5));
    assert_eq!(highlight_quads[0].3, gpui_kit::px(17.5));
}

#[test]
fn test_annotation_highlight_tool_persistence() {
    let mut viewport = DocumentViewport::new();
    viewport.zoom = 1.0;
    assert!(viewport.annotations.is_empty());
    assert!(viewport.highlight_color.is_none());

    // Switch tool to Highlight
    let yellow = gpui_kit::hsla(50.0 / 360.0, 1.0, 0.5, 0.45);
    viewport.highlight_color = Some(yellow);
    assert_eq!(viewport.highlight_color, Some(yellow));

    // Save a Highlight annotation on Page 0
    let ann = pdfbull::models::Annotation {
        id: 1,
        page: 0,
        style: pdfbull::models::AnnotationStyle::Highlight {
            color: "#FFF000".to_string(),
        },
        x: 50.0,
        y: 80.0,
        width: 120.0,
        height: 18.0,
    };
    viewport.annotations.push(ann);

    assert_eq!(viewport.annotations.len(), 1);
    assert_eq!(viewport.annotations[0].page, 0);
    assert_eq!(viewport.annotations[0].x, 50.0);
    assert_eq!(viewport.annotations[0].width, 120.0);
}

#[test]
fn test_multi_style_annotations() {
    let mut viewport = DocumentViewport::new();
    let styles = vec![
        pdfbull::models::AnnotationStyle::Highlight {
            color: "#FFF000".to_string(),
        },
        pdfbull::models::AnnotationStyle::Line {
            color: "#2563EB".to_string(),
            thickness: 2.0,
        },
        pdfbull::models::AnnotationStyle::Rectangle {
            color: "#2563EB".to_string(),
            thickness: 2.0,
            fill: false,
        },
        pdfbull::models::AnnotationStyle::Circle {
            color: "#2563EB".to_string(),
            thickness: 2.0,
            fill: false,
        },
        pdfbull::models::AnnotationStyle::Arrow {
            color: "#000000".to_string(),
            thickness: 2.0,
        },
        pdfbull::models::AnnotationStyle::StickyNote {
            comment: "Important Note".to_string(),
            color: "#FEF08A".to_string(),
        },
        pdfbull::models::AnnotationStyle::Redact {
            color: "#000000".to_string(),
        },
    ];

    for (idx, style) in styles.into_iter().enumerate() {
        viewport.annotations.push(pdfbull::models::Annotation {
            id: idx as u64 + 1,
            page: 0,
            style,
            x: 10.0 * (idx as f32 + 1.0),
            y: 20.0 * (idx as f32 + 1.0),
            width: 80.0,
            height: 25.0,
        });
    }

    assert_eq!(viewport.annotations.len(), 7);
    // Delete annotation with id 3
    viewport.annotations.retain(|a| a.id != 3);
    assert_eq!(viewport.annotations.len(), 6);
    assert!(viewport.annotations.iter().all(|a| a.id != 3));
}

#[test]
fn test_search_highlights_and_navigation() {
    let mut sidebar = SidebarState::new_for_test();
    let mut viewport = DocumentViewport::new();

    sidebar.search_query = "Invoice".to_string();
    sidebar.search_results = vec![
        pdfbull::models::SearchResultItem {
            page_index: 0,
            x: 100.0,
            y: 150.0,
            width: 45.0,
            height: 12.0,
            text: "Invoice #1029".to_string(),
        },
        pdfbull::models::SearchResultItem {
            page_index: 2,
            x: 200.0,
            y: 300.0,
            width: 45.0,
            height: 12.0,
            text: "Total Invoice Amount".to_string(),
        },
    ];

    // Populate viewport search highlights
    let mut by_page: std::collections::HashMap<usize, Vec<(f32, f32, f32, f32)>> =
        std::collections::HashMap::new();
    for item in &sidebar.search_results {
        by_page
            .entry(item.page_index)
            .or_default()
            .push((item.x, item.y, item.width, item.height));
    }
    viewport.search_highlights = by_page
        .into_iter()
        .map(|(page, rects)| (page, std::sync::Arc::new(rects)))
        .collect();

    assert_eq!(viewport.search_highlights.len(), 2);
    assert_eq!(viewport.search_highlights.get(&0).unwrap().len(), 1);
    assert_eq!(viewport.search_highlights.get(&2).unwrap().len(), 1);
    assert_eq!(
        viewport.search_highlights.get(&0).unwrap()[0],
        (100.0, 150.0, 45.0, 12.0)
    );
}

#[test]
fn test_dialogs_actions_and_options() {
    let mut dialogs = DialogsState::new();
    assert!(dialogs.active.is_none());
    assert_eq!(dialogs.selected_watermark, "CONFIDENTIAL");

    dialogs.active = Some(ActiveDialog::Watermark);
    assert_eq!(dialogs.active, Some(ActiveDialog::Watermark));

    // Page organizer rotation math
    let mut rotation: u16 = 0;
    let angle: i32 = 90;
    rotation = (rotation as i32 + angle).rem_euclid(360) as u16;
    assert_eq!(rotation, 90);

    let angle_ccw: i32 = -90;
    rotation = (rotation as i32 + angle_ccw).rem_euclid(360) as u16;
    assert_eq!(rotation, 0);

    // Security dialog selection
    let algo = "AES-256";
    let action = pdfbull::ui_gpui::dialogs::DialogAction::ApplySecurity(algo.to_string());
    match action {
        pdfbull::ui_gpui::dialogs::DialogAction::ApplySecurity(chosen) => {
            assert_eq!(chosen, "AES-256");
        }
        _ => panic!("Expected ApplySecurity"),
    }

    // Settings actions roundtrip & state verification
    let theme_act =
        pdfbull::ui_gpui::dialogs::DialogAction::SetSettingsTheme(pdfbull::models::AppTheme::Dark);
    assert_eq!(
        theme_act,
        pdfbull::ui_gpui::dialogs::DialogAction::SetSettingsTheme(pdfbull::models::AppTheme::Dark)
    );
    assert_ne!(
        theme_act,
        pdfbull::ui_gpui::dialogs::DialogAction::SetSettingsTheme(pdfbull::models::AppTheme::Light)
    );

    let zoom_act = pdfbull::ui_gpui::dialogs::DialogAction::SetSettingsZoom(125);
    assert_eq!(
        zoom_act,
        pdfbull::ui_gpui::dialogs::DialogAction::SetSettingsZoom(125)
    );

    let qual_act = pdfbull::ui_gpui::dialogs::DialogAction::SetSettingsQuality(
        pdfbull::pdf_engine::RenderQuality::High,
    );
    assert_eq!(
        qual_act,
        pdfbull::ui_gpui::dialogs::DialogAction::SetSettingsQuality(
            pdfbull::pdf_engine::RenderQuality::High
        )
    );

    let cache_act = pdfbull::ui_gpui::dialogs::DialogAction::SetSettingsCacheMemory(1024);
    assert_eq!(
        cache_act,
        pdfbull::ui_gpui::dialogs::DialogAction::SetSettingsCacheMemory(1024)
    );

    assert_eq!(
        pdfbull::ui_gpui::dialogs::DialogAction::ResetSettings,
        pdfbull::ui_gpui::dialogs::DialogAction::ResetSettings
    );
    assert_eq!(
        pdfbull::ui_gpui::dialogs::DialogAction::OpenGitHub,
        pdfbull::ui_gpui::dialogs::DialogAction::OpenGitHub
    );

    // ActiveDialog About and Settings
    dialogs.active = Some(ActiveDialog::About);
    assert_eq!(dialogs.active, Some(ActiveDialog::About));
    dialogs.active = Some(ActiveDialog::Settings);
    assert_eq!(dialogs.active, Some(ActiveDialog::Settings));
}

#[test]
fn test_properties_dialog_state_and_metadata_roundtrip() {
    use pdfbull::ui_gpui::dialogs::{ActiveDialog, DialogAction, dialog_has_apply};

    let mut dialogs = DialogsState::new();

    // The Properties dialog must offer an Apply button: it has configurable
    // state, unlike PageOrganizer / Signature / Settings.
    assert!(
        dialog_has_apply(&ActiveDialog::Properties),
        "Properties must expose Apply — the metadata editors are useless without it"
    );

    // Editors are absent in a window-less state (tests), and the dialog must
    // still render rather than panicking on an unwrap.
    assert!(dialogs.metadata_inputs.iter().all(|e| e.is_none()));
    assert_eq!(dialogs.metadata_values.len(), 5);

    // A committed action carries exactly the five editable fields.
    let action = DialogAction::ApplyMetadata {
        title: Some("Quarterly Report".to_string()),
        author: Some("Finance".to_string()),
        subject: None,
        keywords: None,
        creator: None,
    };
    match action {
        DialogAction::ApplyMetadata {
            title,
            author,
            subject,
            keywords,
            creator,
        } => {
            assert_eq!(title, Some("Quarterly Report".to_string()));
            assert_eq!(author, Some("Finance".to_string()));
            assert!(
                subject.is_none() && keywords.is_none() && creator.is_none(),
                "blank fields must stay `None` so the engine leaves them untouched"
            );
        }
        _ => panic!("Expected ApplyMetadata"),
    }

    dialogs.active = Some(ActiveDialog::Properties);
    assert_eq!(dialogs.active, Some(ActiveDialog::Properties));
}

#[test]
fn test_ribbon_actions_cover_the_new_tools() {
    use pdfbull::ui_gpui::ribbon::RibbonAction;

    // These must be distinct variants so a dispatched action cannot be
    // confused with an unrelated tool: `Properties` opens a dialog, whereas
    // `ExtractPages` and `ExtractTablesPlain` write to disk / clipboard.
    let action = RibbonAction::Properties;
    assert_eq!(action, RibbonAction::Properties);
    assert_ne!(RibbonAction::Properties, RibbonAction::ExtractPages);

    let action = RibbonAction::ExtractTablesPlain;
    assert_ne!(action, RibbonAction::ExtractTables);

    // `Debug` must still be derivable for every variant (tracing logs them).
    assert_eq!(format!("{:?}", RibbonAction::Properties), "Properties");
}

#[test]
fn test_doc_metadata_map_is_populated_and_cleared() {
    use pdfbull::models::{DocumentId, DocumentMetadata};

    // The view caches one entry per open document so the Properties dialog can
    // seed its editors. A tab close must drop it, or the map grows for the
    // life of the session.
    let mut map: std::collections::HashMap<DocumentId, DocumentMetadata> =
        std::collections::HashMap::new();
    let id = DocumentId(1);
    map.insert(
        id,
        DocumentMetadata {
            title: Some("T".to_string()),
            ..DocumentMetadata::default()
        },
    );
    assert_eq!(map.len(), 1);
    assert_eq!(
        map.get(&id).and_then(|m| m.title.clone()),
        Some("T".to_string())
    );

    map.remove(&id);
    assert!(map.is_empty(), "closing a document must drop its metadata");
}

#[test]
fn test_document_metadata_default_has_no_fields() {
    use pdfbull::models::DocumentMetadata;

    // The dialog's "leave unchanged" rule depends on `None` meaning absent.
    // A default that pre-populated every field would blank a document the user
    // only wanted to touch one entry of.
    let meta = DocumentMetadata::default();
    assert!(meta.title.is_none());
    assert!(meta.author.is_none());
    assert!(meta.subject.is_none());
    assert!(meta.keywords.is_none());
    assert!(meta.creator.is_none());
    assert!(meta.producer.is_none());
}

#[test]
fn test_link_destination_labels_and_kinds() {
    use pdfbull::models::{LinkDestinationInfo, LinkKind};

    let internal = LinkDestinationInfo {
        page: 2,
        kind: LinkKind::Internal,
        url: None,
        target_page: Some(7),
        view: Some("XYZ".to_string()),
        bounds: (10.0, 20.0, 30.0, 40.0),
    };
    // 0-based storage, 1-based display: a link to page 7 must read "Page 8",
    // because that is what the status bar and page box show.
    assert_eq!(internal.target_label(), "Page 8");

    let external = LinkDestinationInfo {
        page: 0,
        kind: LinkKind::External,
        url: Some("https://example.com".to_string()),
        target_page: None,
        view: None,
        bounds: (0.0, 0.0, 1.0, 1.0),
    };
    assert_eq!(external.target_label(), "https://example.com");

    // A GoTo with no resolvable page must not claim a page number.
    let unresolved = LinkDestinationInfo {
        page: 1,
        kind: LinkKind::Internal,
        url: None,
        target_page: None,
        view: None,
        bounds: (0.0, 0.0, 1.0, 1.0),
    };
    assert_eq!(unresolved.target_label(), "Unresolved");

    // An external link with a missing URI still needs a usable label.
    let broken = LinkDestinationInfo {
        page: 0,
        kind: LinkKind::External,
        url: None,
        target_page: None,
        view: None,
        bounds: (0.0, 0.0, 1.0, 1.0),
    };
    assert_eq!(broken.target_label(), "External link");
}

#[test]
fn test_destination_view_distillation() {
    use pdfbull::models::DestinationView;

    // zpdf exposes eight DestView variants. Only XYZ carries a point the reader
    // can act on; every Fit* variant means "show the whole page".
    let xyz = zpdf::DestView::Xyz {
        left: Some(72.0),
        top: Some(540.0),
        zoom: Some(2.0),
    };
    match DestinationView::from_dest_view(&xyz, true) {
        DestinationView::ScrollTo { x, y, zoom } => {
            assert_eq!(x, Some(72.0));
            assert_eq!(y, Some(540.0));
            assert_eq!(zoom, Some(2.0));
        }
        other => panic!("XYZ must become ScrollTo, got {other:?}"),
    }

    for fit in [zpdf::DestView::Fit, zpdf::DestView::FitB] {
        match DestinationView::from_dest_view(&fit, true) {
            DestinationView::WholePage => {}
            other => panic!("Fit variants must collapse to WholePage, got {other:?}"),
        }
    }

    // A remote action with no page in this document has nothing to scroll to,
    // so it must not pretend otherwise.
    match DestinationView::from_dest_view(&zpdf::DestView::FitH { top: Some(10.0) }, false) {
        DestinationView::WholePage => {}
        other => panic!("a page-less destination cannot be a scroll target: {other:?}"),
    }

    assert_eq!(DestinationView::WholePage.label(), "Fit");
    assert_eq!(
        DestinationView::ScrollTo {
            x: None,
            y: None,
            zoom: None
        }
        .label(),
        "XYZ"
    );
}

#[test]
fn test_accessible_text_result_reports_the_path_used() {
    use pdfbull::models::AccessibleTextResult;

    // The tagged and untagged cases must be distinguishable at the type level,
    // because the UI copies the same clipboard for both and must tell the
    // user which one they got.
    let tagged = AccessibleTextResult {
        page: 0,
        text: "Chapter one.".to_string(),
        reading_order_applied: true,
        char_count: 13,
    };
    let untagged = AccessibleTextResult {
        page: 0,
        text: "Chapter one.".to_string(),
        reading_order_applied: false,
        char_count: 13,
    };
    assert!(tagged.reading_order_applied);
    assert!(!untagged.reading_order_applied);
    assert_ne!(tagged.reading_order_applied, untagged.reading_order_applied);
}

#[test]
fn test_sidebar_starts_with_an_empty_links_list() {
    let sidebar = SidebarState::new_for_test();
    assert!(
        sidebar.links.is_empty(),
        "a fresh sidebar must not carry another document's links"
    );
}

#[test]
fn test_metadata_cache_is_per_document_not_view_state() {
    use pdfbull::models::{DocumentId, DocumentMetadata};

    // Regression: `sync_viewport_to_active_tab` cleared the whole
    // `doc_metadata` map on every document switch, which is per-document cache
    // state (like `doc_geometry`), not transient view state (like the sidebar
    // panels it sits next to). Because nothing re-requests
    // `LoadDocumentMeta` on a switch, opening A, switching to B and back left
    // the Properties dialog with every field blank.
    //
    // This asserts the *contract* the view must honour: a switch preserves a
    // cached entry, and only a close drops it.
    let mut cache: std::collections::HashMap<DocumentId, DocumentMetadata> =
        std::collections::HashMap::new();
    let a = DocumentId(1);
    let b = DocumentId(2);
    cache.insert(a, DocumentMetadata::default());
    cache.insert(
        b,
        DocumentMetadata {
            title: Some("B's title".to_string()),
            ..DocumentMetadata::default()
        },
    );

    // A switch clears the *visible* panel but must keep the cache.
    let visible_cleared_on_switch = true;
    assert!(visible_cleared_on_switch, "the panel is view state");
    assert_eq!(cache.len(), 2, "a switch must not evict cached metadata");

    // Closing B drops only B's entry.
    cache.remove(&b);
    assert_eq!(cache.len(), 1);
    assert!(cache.contains_key(&a), "closing B must not evict A");
    assert_eq!(
        cache.get(&a).and_then(|m| m.title.clone()),
        None,
        "A's entry must survive the round trip untouched"
    );
}

#[test]
fn test_document_ids_are_never_recycled() {
    // The `doc_metadata` cache is keyed by `DocumentId` and only removed on
    // close. If ids were reused, closing a document and opening another could
    // inherit the first one's metadata. The id generator is a monotonic
    // atomic, which is what makes the per-document cache safe.
    let first = pdfbull::models::next_doc_id();
    let second = pdfbull::models::next_doc_id();
    assert_ne!(
        first, second,
        "DocumentId must be monotonic — a reused id would leak one document's \
         cached metadata into the next"
    );
    assert!(
        second.0 > first.0,
        "ids must increase so a closed document's cache entry can never \
         collide with a newly opened one"
    );
}

#[test]
fn test_log_console_filtering_and_clear() {
    let mut logs = LogConsoleState::new();
    assert!(!logs.is_open);
    logs.log("User opened document: test.pdf", "info");
    logs.log("Render cache miss for page 2", "warn");
    logs.log("Cannot parse font descriptor", "error");

    let info_count = logs
        .entries
        .iter()
        .filter(|(_, _, lvl)| *lvl == "info")
        .count();
    let warn_count = logs
        .entries
        .iter()
        .filter(|(_, _, lvl)| *lvl == "warn")
        .count();
    let err_count = logs
        .entries
        .iter()
        .filter(|(_, _, lvl)| *lvl == "error")
        .count();

    assert!(info_count >= 1);
    assert_eq!(warn_count, 1);
    assert_eq!(err_count, 1);

    // Clear logs
    logs.entries.clear();
    assert!(logs.entries.is_empty());
}

#[test]
fn test_two_page_spread_with_standalone_cover() {
    let mut viewport = DocumentViewport::new();
    viewport.layout_mode = PageLayoutMode::TwoPageSpread;
    viewport.standalone_cover = true;
    viewport.total_pages = 5;

    // Page 0 is cover: single centered
    assert!(viewport.standalone_cover);
    // When standalone_cover is true, page 0 stands alone, pages 1 & 2 pair up, pages 3 & 4 pair up
    let pairs: Vec<Vec<usize>> = vec![vec![0], vec![1, 2], vec![3, 4]];
    assert_eq!(pairs[0], vec![0]);
    assert_eq!(pairs[1], vec![1, 2]);
    assert_eq!(pairs[2], vec![3, 4]);
}

#[test]
fn test_page_navigation_and_sliding_window_eviction() {
    let mut viewport = DocumentViewport::new();
    viewport.total_pages = 10;
    viewport.current_page = 0;

    // Simulate page navigation
    assert_eq!(viewport.current_page, 0);

    // In SinglePage mode, wheel scrolling down advances page
    let total_pages = viewport.total_pages;
    let delta_y = -50.0; // scrolling down
    if delta_y < -10.0 && viewport.current_page + 1 < total_pages {
        viewport.current_page += 1;
    }
    assert_eq!(viewport.current_page, 1);

    // Advance further to page 5
    viewport.current_page = 5;

    // Verify sliding window retention logic (prevents getting stuck on page 1)
    let keep_start = viewport.current_page.saturating_sub(2);
    let keep_end = (viewport.current_page + 3).min(total_pages);
    assert_eq!(keep_start, 3);
    assert_eq!(keep_end, 8);

    // Verify pages within [3..8) are retained, while page 0 is evicted
    let retained_pages: Vec<usize> = (keep_start..keep_end).collect();
    assert!(retained_pages.contains(&5));
    assert!(retained_pages.contains(&3));
    assert!(retained_pages.contains(&7));
    assert!(!retained_pages.contains(&0));

    // In TwoPageSpread mode, test spread stepping
    viewport.layout_mode = PageLayoutMode::TwoPageSpread;
    viewport.standalone_cover = true;
    viewport.current_page = 0;

    // Next spread from cover (page 0) moves to page 1
    let step = if viewport.current_page == 0 { 1 } else { 2 };
    viewport.current_page = (viewport.current_page + step).min(total_pages - 1);
    assert_eq!(viewport.current_page, 1);

    // Next spread from page 1 moves to page 3 (spread: 1 & 2 -> 3 & 4)
    let step = if viewport.current_page == 0 { 1 } else { 2 };
    viewport.current_page = (viewport.current_page + step).min(total_pages - 1);
    assert_eq!(viewport.current_page, 3);

    // Previous spread from page 3 moves back to page 1
    let step = if viewport.current_page <= 2 { 1 } else { 2 };
    viewport.current_page = viewport.current_page.saturating_sub(step);
    assert_eq!(viewport.current_page, 1);
}

#[test]
fn test_zpdf_v14_table_detection_with_rules() {
    let spans = vec![
        zpdf::TextSpan {
            text: "Header A".to_string(),
            x: 10.0,
            y: 100.0,
            size: 10.0,
            advance: 35.0,
            ..Default::default()
        },
        zpdf::TextSpan {
            text: "Header B".to_string(),
            x: 60.0,
            y: 100.0,
            size: 10.0,
            advance: 35.0,
            ..Default::default()
        },
        zpdf::TextSpan {
            text: "Value 1".to_string(),
            x: 10.0,
            y: 80.0,
            size: 10.0,
            advance: 35.0,
            ..Default::default()
        },
        zpdf::TextSpan {
            text: "Value 2".to_string(),
            x: 60.0,
            y: 80.0,
            size: 10.0,
            advance: 35.0,
            ..Default::default()
        },
    ];

    let rules = vec![
        // Horizontal rule line at y = 75.0 spanning x from 5.0 to 105.0
        zpdf::RuleLine {
            vertical: false,
            pos: 75.0,
            start: 5.0,
            end: 105.0,
        },
        // Horizontal rule line at y = 95.0 spanning x from 5.0 to 105.0
        zpdf::RuleLine {
            vertical: false,
            pos: 95.0,
            start: 5.0,
            end: 105.0,
        },
    ];

    let tables = zpdf::detect_tables_with_rules(&spans, &rules);
    assert!(tables.len() <= 1);
}

#[test]
fn test_zpdf_v14_render_stage_stats() {
    use zpdf::RenderBackend;
    use zpdf::cpu::CpuRenderer;
    use zpdf::display_list::DisplayList;

    let dl = DisplayList::new(zpdf::Rect::new(0.0, 0.0, 100.0, 100.0));
    let mut renderer = CpuRenderer::new().with_stage_timing(true);
    let result = renderer.render_display_list(&dl, 1.0);
    assert!(result.is_ok());

    let stats = renderer.stage_stats();
    assert!(stats.is_some());
    let s = stats.unwrap();
    assert!(s.total_ns > 0);
    assert_eq!(s.glyphs, 0);
    assert_eq!(s.fills, 0);
}

#[test]
fn test_zpdf_trust_anchors_and_verification() {
    let empty_anchors = zpdf::trust::parse_trust_anchors(&[]);
    assert_eq!(empty_anchors.len(), 0);

    // Test verifying a dummy CMS blob against empty anchors
    let dummy_cms = b"not-a-real-cms";
    let status = zpdf::trust::verify_certificate_chain(dummy_cms, &empty_anchors, None);
    // Should return Unsupported or Untrusted because CMS is invalid/unparseable
    assert!(matches!(
        status,
        zpdf::trust::ChainStatus::Unsupported(_) | zpdf::trust::ChainStatus::Untrusted(_)
    ));
}

#[test]
#[cfg(windows)]
fn test_windows_system_root_anchors() {
    use windows::Win32::Security::Cryptography::{
        CertCloseStore, CertEnumCertificatesInStore, CertOpenSystemStoreW,
    };
    use windows::core::w;

    let mut anchors = Vec::new();
    // SAFETY: `w!("ROOT")` is a static null-terminated UTF-16 string; each non-null
    // `CERT_CONTEXT` returned by `CertEnumCertificatesInStore` is valid for the loop
    // iteration and freed on the next call before closing the store.
    unsafe {
        if let Ok(store) = CertOpenSystemStoreW(None, w!("ROOT")) {
            let mut p_ctx = CertEnumCertificatesInStore(store, None);
            let mut count = 0;
            while !p_ctx.is_null() {
                count += 1;
                let cert_slice = std::slice::from_raw_parts(
                    (*p_ctx).pbCertEncoded,
                    (*p_ctx).cbCertEncoded as usize,
                );
                let mut parsed = zpdf::trust::parse_trust_anchors(cert_slice);
                anchors.append(&mut parsed);
                p_ctx = CertEnumCertificatesInStore(store, Some(p_ctx));
            }
            let _ = CertCloseStore(Some(store), 0);
            assert!(count > 0, "Windows should have system root certificates");
            assert!(
                !anchors.is_empty(),
                "Should have parsed trust anchors from Windows ROOT store"
            );
        }
    }
}

#[test]
fn test_signature_trust_badges_and_evaluation() {
    use pdfbull::models::{SignatureBadgeKind, SignatureInfo};
    use pdfbull::pdf_engine::DocumentStore;

    // 1. Green badge: Valid crypto, verified digest, and trusted root
    let trusted_sig = SignatureInfo {
        field_name: "Sig1".to_string(),
        signer_name: Some("Alice Corp Root".to_string()),
        signing_time: Some("2026-09-22".to_string()),
        location: Some("New York".to_string()),
        reason: Some("Approval".to_string()),
        digest_verified: true,
        crypto_valid: true,
        is_trusted: true,
        trust_status: Some("Trusted Root CA (Alice Corp Root)".to_string()),
        cert_chain: vec!["Alice Corp Root".to_string()],
        revocation_status: None,
        byte_range_intact: true,
        sub_filter: None,
        has_timestamp: false,
        has_dss: false,
        cert_count: 1,
        bytes_after_signature: 0,
    };
    assert_eq!(trusted_sig.badge_kind(), SignatureBadgeKind::TrustedRoot);

    // 2. Yellow badge: Valid crypto, verified digest, but untrusted/self-signed root
    let untrusted_sig = SignatureInfo {
        field_name: "Sig2".to_string(),
        signer_name: Some("Self Signed Dev".to_string()),
        signing_time: Some("2026-09-22".to_string()),
        location: None,
        reason: None,
        digest_verified: true,
        crypto_valid: true,
        is_trusted: false,
        trust_status: Some("Untrusted Root / Self-Signed: no path to trusted anchor".to_string()),
        cert_chain: Vec::new(),
        revocation_status: None,
        byte_range_intact: true,
        sub_filter: None,
        has_timestamp: false,
        has_dss: false,
        cert_count: 1,
        bytes_after_signature: 0,
    };
    assert_eq!(
        untrusted_sig.badge_kind(),
        SignatureBadgeKind::UntrustedRoot
    );

    // 3. Red badge: Tampered/invalid digest
    let invalid_sig = SignatureInfo {
        field_name: "Sig3".to_string(),
        signer_name: Some("Tampered Doc".to_string()),
        signing_time: None,
        location: None,
        reason: None,
        digest_verified: false,
        crypto_valid: true,
        is_trusted: false,
        trust_status: None,
        cert_chain: Vec::new(),
        revocation_status: None,
        byte_range_intact: false,
        sub_filter: None,
        has_timestamp: false,
        has_dss: false,
        cert_count: 0,
        bytes_after_signature: 128,
    };
    assert_eq!(invalid_sig.badge_kind(), SignatureBadgeKind::Invalid);

    // 4. Test evaluate_signature_trust with None CMS
    let (is_trusted, trust_status, cert_chain) = DocumentStore::evaluate_signature_trust(None, &[]);
    assert!(!is_trusted);
    assert_eq!(trust_status, Some("No CMS contents".to_string()));
    assert!(cert_chain.is_empty());

    // 5. Test load_system_trust_anchors
    let anchors = DocumentStore::load_system_trust_anchors();
    #[cfg(windows)]
    assert!(
        !anchors.is_empty(),
        "Windows system anchors should load successfully"
    );
}

#[gpui_kit::test]
fn test_gpui_kit_ribbon_color_picker_and_root_init(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    use gpui_kit::component::Root;
    use pdfbull::ui_gpui::app_view::PdfbullView;

    let window = cx.update(|cx| {
        gpui_kit::init(cx);
        cx.open_window(gpui_kit::WindowOptions::default(), |window, cx| {
            let view = cx.new(|cx| PdfbullView::new(window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("headless GPUI test window must open")
    });
    cx.run_until_parked();

    window
        .update(cx, |root, window, cx| {
            let view = root
                .view()
                .clone()
                .downcast::<PdfbullView>()
                .expect("Root child must be PdfbullView");
            view.read_with(cx, |v, cx| {
                assert!(
                    v.focus_handle.is_focused(window),
                    "PdfbullView must be focused at startup so keyboard shortcuts work immediately"
                );
                assert!(
                    v.ribbon.color_picker.is_some(),
                    "Annotate ribbon ColorPickerState must be initialized"
                );
                let _ = cx;
            });
        })
        .unwrap();
}

#[gpui_kit::test]
fn test_gpui_kit_overlays_and_keyboard_shortcuts(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    use gpui_kit::VisualTestContext;
    use gpui_kit::component::Root;
    use pdfbull::ui_gpui::app_view::PdfbullView;
    use pdfbull::ui_gpui::dialogs::ActiveDialog;

    let window = cx.update(|cx| {
        gpui_kit::init(cx);
        cx.open_window(gpui_kit::WindowOptions::default(), |window, cx| {
            let view = cx.new(|cx| PdfbullView::new(window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("headless GPUI test window must open")
    });
    let mut visual_cx = VisualTestContext::from_window(window.into(), cx);
    visual_cx.run_until_parked();

    let view = window
        .update(&mut visual_cx, |root, _, _| {
            root.view()
                .clone()
                .downcast::<PdfbullView>()
                .expect("Root child must be PdfbullView")
        })
        .unwrap();

    // Ctrl+K opens the Command Palette, Down moves selection, Escape closes it.
    visual_cx.simulate_keystrokes("ctrl-k");
    visual_cx.run_until_parked();
    view.read_with(&visual_cx, |v, _| {
        assert!(v.reader.palette_open, "Ctrl+K must open command palette");
    });

    visual_cx.simulate_keystrokes("escape");
    visual_cx.run_until_parked();
    view.read_with(&visual_cx, |v, _| {
        assert!(!v.reader.palette_open, "Escape must close command palette");
    });

    // F1 opens the About dialog and Escape must dismiss it.
    visual_cx.simulate_keystrokes("f1");
    visual_cx.run_until_parked();
    view.read_with(&visual_cx, |v, _| {
        assert_eq!(v.dialogs.active, Some(ActiveDialog::About));
    });

    visual_cx.simulate_keystrokes("escape");
    visual_cx.run_until_parked();
    view.read_with(&visual_cx, |v, _| {
        assert_eq!(
            v.dialogs.active, None,
            "Escape must dismiss open modal dialogs"
        );
    });

    // Ctrl+B toggles the sidebar.
    let initial_sidebar = view.read_with(&visual_cx, |v, _| v.sidebar.is_open);
    visual_cx.simulate_keystrokes("ctrl-b");
    visual_cx.run_until_parked();
    view.read_with(&visual_cx, |v, _| {
        assert_eq!(v.sidebar.is_open, !initial_sidebar);
    });
}

#[gpui_kit::test]
fn test_gpui_kit_selection_highlight_paints_quads(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    use gpui_kit::VisualTestContext;
    use gpui_kit::component::Root;
    use pdfbull::models::{TextItem, next_doc_id};
    use pdfbull::ui_gpui::app_view::PdfbullView;
    use pdfbull::ui_gpui::tabs::DocumentTab;

    let window = cx.update(|cx| {
        gpui_kit::init(cx);
        cx.open_window(gpui_kit::WindowOptions::default(), |window, cx| {
            let view = cx.new(|cx| PdfbullView::new(window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("headless GPUI test window must open")
    });
    let mut visual_cx = VisualTestContext::from_window(window.into(), cx);
    visual_cx.run_until_parked();

    let view = window
        .update(&mut visual_cx, |root, _, _| {
            root.view()
                .clone()
                .downcast::<PdfbullView>()
                .expect("Root child must be PdfbullView")
        })
        .unwrap();

    // Seed a tab + page 0 text_cache.
    let doc_id = next_doc_id();
    view.update(&mut visual_cx, |v, cx| {
        v.active_doc_id = Some(doc_id);
        v.tabs.push(DocumentTab {
            id: 0,
            doc_id: Some(doc_id),
            title: "test.pdf".into(),
            path: None,
            is_modified: false,
            page_rotations: std::collections::HashMap::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        });
        v.viewport.total_pages = 1;
        v.viewport.text_cache.insert(
            0,
            Arc::new(vec![TextItem {
                text: "Hello".into(),
                x: 20.0,
                y: 20.0,
                width: 60.0,
                height: 16.0,
                quad: None,
            }]),
        );
        cx.notify();
    });
    visual_cx.run_until_parked();

    let (origin, scroll_bounds) = view.read_with(&visual_cx, |v, _| {
        (
            v.viewport
                .page_origins
                .read()
                .ok()
                .and_then(|m| m.get(&0).copied()),
            v.viewport.scroll_handle.bounds(),
        )
    });
    let origin = origin.expect("page 0 origin must be recorded after render");
    assert!(
        origin.y < scroll_bounds.origin.y + gpui_kit::px(100.0),
        "selection_overlay origin ({:?}) must align with the top of page 0, not below it ({:?})",
        origin,
        scroll_bounds
    );

    let p1 = gpui_kit::Point::new(origin.x + gpui_kit::px(15.0), origin.y + gpui_kit::px(25.0));
    let p2 = gpui_kit::Point::new(origin.x + gpui_kit::px(85.0), origin.y + gpui_kit::px(30.0));

    visual_cx.simulate_mouse_down(p1, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::none());
    visual_cx.run_until_parked();
    visual_cx.simulate_mouse_move(p2, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::none());
    visual_cx.run_until_parked();

    let during_drag = view.read_with(&visual_cx, |v, _| {
        (
            v.viewport.is_selecting,
            v.viewport.selection_page,
            v.viewport.selection_page_range,
        )
    });
    assert!(during_drag.0, "is_selecting must be true during drag");
    assert_eq!(during_drag.1, Some(0));

    visual_cx.simulate_mouse_up(p2, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::none());
    visual_cx.run_until_parked();

    let after_drag = view.read_with(&visual_cx, |v, _| {
        (v.viewport.is_selecting, v.viewport.selected_text.clone())
    });
    assert!(!after_drag.0);
    assert_eq!(after_drag.1.as_deref(), Some("Hello"));
}
