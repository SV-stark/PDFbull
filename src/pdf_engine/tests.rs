use super::*;

#[test]
fn test_render_key_equality() {
    let doc_id = DocumentId(1);
    let key1 = RenderKey {
        doc_id,
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let key2 = RenderKey {
        doc_id,
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    assert_eq!(key1, key2);
}

#[test]
fn test_render_key_different_pages() {
    let doc_id = DocumentId(1);
    let key1 = RenderKey {
        doc_id,
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let key2 = RenderKey {
        doc_id,
        page_num: 1,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    assert_ne!(key1, key2);
}

#[test]
fn test_render_key_different_scales() {
    let doc_id = DocumentId(1);
    let key1 = RenderKey {
        doc_id,
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let key2 = RenderKey {
        doc_id,
        page_num: 0,
        scale: 200,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    assert_ne!(key1, key2);
}

#[test]
fn test_render_key_different_documents() {
    let key1 = RenderKey {
        doc_id: DocumentId(1),
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let key2 = RenderKey {
        doc_id: DocumentId(2),
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    assert_ne!(key1, key2);
}

#[test]
fn test_render_key_distinguishes_scale() {
    let doc_id = DocumentId(1);
    let key_low = RenderKey {
        doc_id,
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let key_high = RenderKey {
        doc_id,
        page_num: 0,
        scale: 200,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    assert_ne!(key_low, key_high);
}

#[test]
fn test_search_spans_handles_case_insensitive_matching() {
    // `search_spans` with case_sensitive=false should find matches regardless
    // of case, and return accurate per-character bounds.
    let spans = vec![zpdf::TextSpan {
        text: "Hello World".to_string(),
        x: 10.0,
        y: 100.0,
        size: 12.0,
        advance: 60.0,
        ..Default::default()
    }];
    let hits = zpdf::search_spans(&spans, "world", false);
    assert_eq!(hits.len(), 1, "case-insensitive search should find 'world'");
    assert_eq!(hits[0].line, "Hello World");
    assert_eq!(hits[0].start, 6);
    assert_eq!(hits[0].len, 5);
}

#[test]
fn test_search_spans_returns_empty_for_empty_query() {
    let spans = vec![zpdf::TextSpan {
        text: "Hello".to_string(),
        x: 0.0,
        y: 100.0,
        size: 12.0,
        advance: 50.0,
        ..Default::default()
    }];
    let hits = zpdf::search_spans(&spans, "", false);
    assert!(hits.is_empty(), "empty query should return no hits");
}

#[test]
fn test_search_spans_case_sensitive_distinction() {
    let spans = vec![zpdf::TextSpan {
        text: "Hello World".to_string(),
        x: 0.0,
        y: 100.0,
        size: 12.0,
        advance: 60.0,
        ..Default::default()
    }];
    let hits = zpdf::search_spans(&spans, "world", true);
    assert!(
        hits.is_empty(),
        "case-sensitive search should not find 'world' in 'Hello World'"
    );
    let hits = zpdf::search_spans(&spans, "World", true);
    assert_eq!(hits.len(), 1, "case-sensitive search should find 'World'");
}

#[test]
fn test_render_cache_creation() {
    let cache = RenderCache::new(10, 100);
    assert_eq!(
        cache.get(&RenderKey {
            doc_id: DocumentId(1),
            page_num: 0,
            scale: 100,
            rotation: 0,
            auto_crop: false,
            quality: RenderQuality::Medium,
            filter: RenderFilter::None,
        }),
        None
    );
}

#[test]
fn test_render_cache_insert_and_get() {
    let cache = RenderCache::new(10, 1024);
    let key = RenderKey {
        doc_id: DocumentId(1),
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let result = crate::models::RenderResult {
        width: 100,
        height: 100,
        data: vec![0u8; 100].into(),
    };
    cache.put(key.clone(), result.clone());
    let cached = cache.get(&key);
    assert!(cached.is_some());
    assert_eq!(cached.unwrap().width, 100);
}

#[test]
fn test_render_started_before_an_invalidation_is_not_cached() {
    // Regression: every worker shares one `RenderCache` but holds its own
    // document state. `ToggleLayer` is broadcast to all of them, so a worker
    // that had not yet dequeued the broadcast still held the pre-toggle
    // layer state: it rendered, then called `put` *after* another worker had
    // already invalidated. `invalidate_document` can only remove keys present
    // at the instant it runs, so the stale bitmap survived and toggling a
    // layer off appeared to do nothing.
    //
    // A generation captured at render start closes that window: the late
    // `put_if_current` notices the document changed and declines to store.
    let cache = RenderCache::new(10, 1024);
    let doc = DocumentId(7);
    let key = RenderKey {
        doc_id: doc,
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let result = crate::models::RenderResult {
        width: 10,
        height: 10,
        data: vec![0u8; 10].into(),
    };

    // A render starts, capturing the current generation.
    let started_at = cache.generation(doc);

    // Meanwhile another worker processes the toggle.
    cache.invalidate_document(doc);

    // The in-flight render now finishes. It must not repopulate the cache.
    let stored = cache.put_if_current(key.clone(), result, started_at);
    assert!(!stored, "a stale render was cached after invalidation");
    assert!(
        cache.get(&key).is_none(),
        "the stale bitmap is reachable by a later request"
    );
}

#[test]
fn test_render_after_an_invalidation_is_still_cached() {
    // The generation guard must not disable caching outright: a render that
    // starts *after* the invalidation is current and should be stored.
    let cache = RenderCache::new(10, 1024);
    let doc = DocumentId(8);
    let key = RenderKey {
        doc_id: doc,
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let result = crate::models::RenderResult {
        width: 10,
        height: 10,
        data: vec![0u8; 10].into(),
    };

    cache.invalidate_document(doc);
    let started_at = cache.generation(doc);
    assert!(cache.put_if_current(key.clone(), result, started_at));
    assert!(cache.get(&key).is_some());
}

#[test]
fn test_tracked_render_keys_stay_bounded_per_document() {
    // Regression: `doc_keys` retained every key ever rendered for the life
    // of the document -- the same unbounded growth its own removed-`Vec`
    // comment claimed to have fixed. Continuous wheel zoom mints a distinct
    // key per quantised scale crossed with rotation/filter/quality, and
    // `quick_cache` evicts without notifying `doc_keys`.
    let cache = RenderCache::new(4096, 64 * 1024 * 1024);
    let doc = DocumentId(9);

    for i in 0..(MAX_TRACKED_KEYS_PER_DOC * 4) {
        let key = RenderKey {
            doc_id: doc,
            page_num: (i % 40),
            scale: 50 + (i % 400) as u32,
            rotation: (i % 4) as i32,
            auto_crop: false,
            quality: RenderQuality::Medium,
            filter: RenderFilter::None,
        };
        cache.put(
            key,
            crate::models::RenderResult {
                width: 2,
                height: 2,
                data: vec![0u8; 4].into(),
            },
        );
    }

    let tracked = cache.tracked_key_count(doc).unwrap_or(0);
    assert!(
        tracked <= MAX_TRACKED_KEYS_PER_DOC,
        "tracked {tracked} keys for one document, cap is {MAX_TRACKED_KEYS_PER_DOC}"
    );
}

#[test]
fn test_closing_a_document_releases_its_key_index() {
    // `tracked_document_count` must return to zero after a close, otherwise
    // the per-document index grows for the life of the process.
    let cache = RenderCache::new(64, 8 * 1024 * 1024);
    let docs: Vec<DocumentId> = (0..8).map(DocumentId).collect();
    for &doc in &docs {
        cache.put(
            RenderKey {
                doc_id: doc,
                page_num: 0,
                scale: 100,
                rotation: 0,
                auto_crop: false,
                quality: RenderQuality::Low,
                filter: RenderFilter::None,
            },
            crate::models::RenderResult {
                width: 2,
                height: 2,
                data: vec![0u8; 4].into(),
            },
        );
    }
    assert_eq!(cache.tracked_document_count(), docs.len());

    for &doc in &docs {
        cache.remove_document(doc);
    }
    assert_eq!(cache.tracked_document_count(), 0);
}

#[test]
fn test_render_cache_overwrite() {
    let cache = RenderCache::new(10, 1024);
    let key = RenderKey {
        doc_id: DocumentId(1),
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let result1 = crate::models::RenderResult {
        width: 100,
        height: 100,
        data: vec![0u8; 100].into(),
    };
    let result2 = crate::models::RenderResult {
        width: 200,
        height: 200,
        data: vec![0u8; 200].into(),
    };
    cache.put(key.clone(), result1);
    cache.put(key.clone(), result2);
    let cached = cache.get(&key);
    assert_eq!(cached.unwrap().width, 200);
}

#[test]
fn test_render_cache_different_keys() {
    let cache = RenderCache::new(10, 1024);
    let key1 = RenderKey {
        doc_id: DocumentId(1),
        page_num: 0,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let key2 = RenderKey {
        doc_id: DocumentId(1),
        page_num: 1,
        scale: 100,
        rotation: 0,
        auto_crop: false,
        quality: RenderQuality::Medium,
        filter: RenderFilter::None,
    };
    let result1 = crate::models::RenderResult {
        width: 100,
        height: 100,
        data: vec![0u8; 100].into(),
    };
    let result2 = crate::models::RenderResult {
        width: 200,
        height: 200,
        data: vec![0u8; 200].into(),
    };
    cache.put(key1.clone(), result1);
    cache.put(key2.clone(), result2);
    assert_eq!(cache.get(&key1).unwrap().width, 100);
    assert_eq!(cache.get(&key2).unwrap().width, 200);
}

#[test]
fn test_apply_filter_inverted() {
    let mut data = vec![100, 150, 200, 255, 50, 75, 100, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::Inverted);
    assert_eq!(data[0], 155);
    assert_eq!(data[1], 105);
    assert_eq!(data[2], 55);
}

#[test]
fn test_apply_filter_eco_bright() {
    let mut data = vec![250, 250, 250, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::Eco);
    assert_eq!(data[0], 255);
    assert_eq!(data[1], 255);
    assert_eq!(data[2], 255);
}

#[test]
fn test_apply_filter_eco_dark() {
    let mut data = vec![100, 100, 100, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::Eco);
    assert_eq!(data[0], 100);
    assert_eq!(data[1], 100);
    assert_eq!(data[2], 100);
}

#[test]
fn test_apply_filter_black_white_high() {
    let mut data = vec![200, 200, 200, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::BlackWhite);
    assert_eq!(data[0], 255);
    assert_eq!(data[1], 255);
    assert_eq!(data[2], 255);
}

#[test]
fn test_apply_filter_black_white_low() {
    let mut data = vec![50, 50, 50, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::BlackWhite);
    assert_eq!(data[0], 0);
    assert_eq!(data[1], 0);
    assert_eq!(data[2], 0);
}

#[test]
fn test_apply_filter_lighten() {
    let mut data = vec![100, 100, 100, 255, 230, 230, 230, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::Lighten);
    assert_eq!(data[0], 120);
    assert_eq!(data[1], 120);
    assert_eq!(data[2], 120);
    assert_eq!(data[4], 250);
}

#[test]
fn test_apply_filter_lighten_saturation() {
    let mut data = vec![245, 245, 245, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::Lighten);
    assert_eq!(data[0], 255);
    assert_eq!(data[1], 255);
    assert_eq!(data[2], 255);
}

#[test]
fn test_apply_filter_no_shadow_bright() {
    let mut data = vec![235, 235, 235, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::NoShadow);
    assert_eq!(data[0], 255);
    assert_eq!(data[1], 255);
    assert_eq!(data[2], 255);
}

#[test]
fn test_apply_filter_no_shadow_dark() {
    let mut data = vec![100, 100, 100, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::NoShadow);
    assert_eq!(data[0], 100);
    assert_eq!(data[1], 100);
    assert_eq!(data[2], 100);
}

#[test]
fn test_apply_filter_grayscale() {
    let mut data = vec![100, 150, 200, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::Grayscale);
    let luma = ((100 * 299 + 150 * 587 + 200 * 114) / 1000) as u8;
    assert_eq!(data[0], luma);
    assert_eq!(data[1], luma);
    assert_eq!(data[2], luma);
}

#[test]
fn test_apply_filter_none_does_nothing() {
    let mut data = vec![100, 150, 200, 255];
    DocumentStore::apply_filter(&mut data, RenderFilter::None);
    assert_eq!(data[0], 100);
    assert_eq!(data[1], 150);
    assert_eq!(data[2], 200);
}

#[test]
fn test_apply_filter_large_buffer() {
    let mut data = vec![0u8; 10000];
    for i in 0..2500 {
        data[i * 4] = 100;
        data[i * 4 + 1] = 150;
        data[i * 4 + 2] = 200;
        data[i * 4 + 3] = 255;
    }
    DocumentStore::apply_filter(&mut data, RenderFilter::Inverted);
    for i in 0..2500 {
        assert_eq!(data[i * 4], 155);
        assert_eq!(data[i * 4 + 1], 105);
        assert_eq!(data[i * 4 + 2], 55);
    }
}

#[test]
fn test_detect_content_bbox_parallel_empty() {
    let data = vec![255u8; 400];
    let result = DocumentStore::detect_content_bbox_parallel(&data, 10, 10);
    assert!(result.is_none());
}

#[test]
fn test_detect_content_bbox_parallel_full() {
    let mut data = vec![255u8; 400];
    data[0] = 100;
    data[4] = 100;
    let result = DocumentStore::detect_content_bbox_parallel(&data, 10, 10);
    assert!(result.is_some());
    let (min_x, min_y, max_x, max_y) = result.unwrap();
    assert!(min_x <= max_x);
    assert!(min_y <= max_y);
}

#[test]
fn test_detect_content_bbox_parallel_with_margin() {
    let mut data = vec![255u8; 40];
    data[0] = 100;
    let result = DocumentStore::detect_content_bbox_parallel(&data, 10, 10);
    assert!(result.is_some());
    let (min_x, min_y, _max_x, _max_y) = result.unwrap();
    assert!(min_x <= 10);
    assert!(min_y <= 10);
}

#[test]
fn test_create_render_cache_defaults() {
    let cache = create_render_cache(10, 0);
    assert!(
        cache
            .get(&RenderKey {
                doc_id: DocumentId(1),
                page_num: 0,
                scale: 100,
                rotation: 0,
                auto_crop: false,
                quality: RenderQuality::Medium,
                filter: RenderFilter::None,
            })
            .is_none()
    );
}

#[test]
fn test_render_options_default() {
    let options = RenderOptions {
        scale: 1.0,
        rotation: 0,
        filter: RenderFilter::None,
        auto_crop: false,
        quality: RenderQuality::Medium,
    };
    assert_eq!(options.scale, 1.0);
    assert_eq!(options.rotation, 0);
}

#[test]
fn test_render_quality_serialization() {
    let json_low = serde_json::to_string(&RenderQuality::Low).unwrap();
    let json_medium = serde_json::to_string(&RenderQuality::Medium).unwrap();
    let json_high = serde_json::to_string(&RenderQuality::High).unwrap();
    assert_eq!(json_low, "\"Low\"");
    assert_eq!(json_medium, "\"Medium\"");
    assert_eq!(json_high, "\"High\"");
}

#[test]
fn test_render_filter_serialization() {
    let json_none = serde_json::to_string(&RenderFilter::None).unwrap();
    let json_grayscale = serde_json::to_string(&RenderFilter::Grayscale).unwrap();
    let json_inverted = serde_json::to_string(&RenderFilter::Inverted).unwrap();
    assert_eq!(json_none, "\"None\"");
    assert_eq!(json_grayscale, "\"Grayscale\"");
    assert_eq!(json_inverted, "\"Inverted\"");
}

#[test]
fn test_render_quality_deserialization() {
    let low: RenderQuality = serde_json::from_str("\"Low\"").unwrap();
    let medium: RenderQuality = serde_json::from_str("\"Medium\"").unwrap();
    let high: RenderQuality = serde_json::from_str("\"High\"").unwrap();
    assert_eq!(low, RenderQuality::Low);
    assert_eq!(medium, RenderQuality::Medium);
    assert_eq!(high, RenderQuality::High);
}

#[test]
fn test_render_filter_deserialization() {
    let none: RenderFilter = serde_json::from_str("\"None\"").unwrap();
    let grayscale: RenderFilter = serde_json::from_str("\"Grayscale\"").unwrap();
    let inverted: RenderFilter = serde_json::from_str("\"Inverted\"").unwrap();
    assert_eq!(none, RenderFilter::None);
    assert_eq!(grayscale, RenderFilter::Grayscale);
    assert_eq!(inverted, RenderFilter::Inverted);
}

#[test]
fn test_crash_investigation() {
    let handle = std::thread::spawn(move || {
        let mut store = DocumentStore::new(create_render_cache(10, 0));
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("tests");
        path.push("test_document.pdf");
        let path_str = path.to_str().unwrap();
        let doc_id = DocumentId(1);
        let open_res = store.open_document(path_str, None, doc_id).unwrap();
        assert!(open_res.page_count > 0);
        let render_options = RenderOptions {
            scale: 1.0,
            rotation: 0,
            filter: RenderFilter::None,
            auto_crop: false,
            quality: RenderQuality::High,
        };
        let render_res = store.render_page(doc_id, 0, render_options).unwrap();
        println!(
            "Rendered page size: {}x{}",
            render_res.width, render_res.height
        );
    });
    handle.join().unwrap();
}

#[test]
fn test_oc_config_overrides() {
    let oc = zpdf::OcConfig::default();
    let target_id = zpdf::ObjectId(42, 0);
    assert!(oc.group_visible(target_id));

    let groups = [target_id];
    let mut overrides = std::collections::HashMap::new();
    overrides.insert(target_id, false);
    let oc = apply_oc_overrides(&oc, &overrides, &groups);
    assert!(!oc.group_visible(target_id));

    let mut overrides2 = std::collections::HashMap::new();
    overrides2.insert(target_id, true);
    let oc = apply_oc_overrides(&oc, &overrides2, &groups);
    assert!(oc.group_visible(target_id));
}

#[test]
fn test_oc_override_preserves_untouched_document_layer_states() {
    // Regression: `apply_oc_overrides` rebuilt `/OCProperties /D` from the
    // overrides map alone, with a hard-coded `/BaseState /ON`, using the
    // document's real config only as an error fallback. A document that hid
    // layers by default therefore opened correctly, but the first toggle of
    // any *other* layer produced a config that no longer listed those in
    // `/OFF` -- so they all became visible. One toggle revealed every layer
    // the author had hidden.
    //
    // Built by round-tripping through a synthetic catalog, since
    // `OcConfig`'s fields are private.
    let hidden_a = zpdf::ObjectId(3, 0);
    let hidden_b = zpdf::ObjectId(4, 0);
    let toggled = zpdf::ObjectId(5, 0);
    let all = [hidden_a, hidden_b, toggled];

    // A base config that hides two of the three groups.
    let base = apply_oc_overrides(
        &zpdf::OcConfig::default(),
        &{
            let mut m = std::collections::HashMap::new();
            m.insert(hidden_a, false);
            m.insert(hidden_b, false);
            m
        },
        &all,
    );
    assert!(!base.group_visible(hidden_a));
    assert!(!base.group_visible(hidden_b));
    assert!(base.group_visible(toggled));

    // Now toggle the *third* layer, leaving the other two alone.
    let after = apply_oc_overrides(
        &base,
        &{
            let mut m = std::collections::HashMap::new();
            m.insert(toggled, false);
            m
        },
        &all,
    );

    assert!(
        !after.group_visible(hidden_a),
        "toggling one layer revealed a layer the document had hidden"
    );
    assert!(
        !after.group_visible(hidden_b),
        "toggling one layer revealed a layer the document had hidden"
    );
    assert!(!after.group_visible(toggled));
}

#[test]
fn test_empty_overrides_return_the_document_config_unchanged() {
    // The pass-through path is the only one that can preserve a document's
    // exact `/BaseState`, so it must not be routed through the synthesizer.
    let base = zpdf::OcConfig::default();
    let out = apply_oc_overrides(&base, &std::collections::HashMap::new(), &[]);
    assert!(out.all_visible());
    assert!(out.group_visible(zpdf::ObjectId(1, 0)));
}

#[test]
fn test_validate_conformance_all_profiles() {
    let store = DocumentStore::new(create_render_cache(10, 0));
    let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.push("tests");
    path.push("test_document.pdf");
    let path_str = path.to_str().unwrap();

    let profiles = [
        (
            "pdfa-1b",
            crate::models::ConformanceFamily::PdfA,
            "PDF/A-1b",
        ),
        (
            "pdfa-2b",
            crate::models::ConformanceFamily::PdfA,
            "PDF/A-2b",
        ),
        (
            "pdfa-3b",
            crate::models::ConformanceFamily::PdfA,
            "PDF/A-3b",
        ),
        (
            "pdfx-1a",
            crate::models::ConformanceFamily::PdfX,
            "PDF/X-1a",
        ),
        ("pdfx-3", crate::models::ConformanceFamily::PdfX, "PDF/X-3"),
        ("pdfx-4", crate::models::ConformanceFamily::PdfX, "PDF/X-4"),
        ("pdfx-6", crate::models::ConformanceFamily::PdfX, "PDF/X-6"),
        (
            "pdfua-1",
            crate::models::ConformanceFamily::PdfUa,
            "PDF/UA-1",
        ),
        (
            "pdfua-2",
            crate::models::ConformanceFamily::PdfUa,
            "PDF/UA-2",
        ),
    ];

    for (prof_str, expected_family, expected_name) in profiles {
        let res = store.validate_conformance(path_str, prof_str);
        assert!(
            res.is_ok(),
            "Validation failed for profile {prof_str}: {res:?}"
        );
        let report = res.unwrap();
        assert_eq!(report.family, expected_family);
        assert_eq!(report.profile, expected_name);
    }

    // Verify invalid profile returns an explicit Err rather than silently falling back
    let err_res = store.validate_conformance(path_str, "unknown-standard-99");
    assert!(
        err_res.is_err(),
        "Expected error for invalid profile string"
    );
}

#[test]
fn test_password_propagation_helpers() {
    let mut store = DocumentStore::new(create_render_cache(10, 0));
    let doc_id = DocumentId(42);
    let path = "test_doc_pw.pdf";
    let pw = "secret_pass";

    assert_eq!(store.password_for_doc(doc_id), b"");
    assert_eq!(store.password_for_path(path), b"");

    store.paths.insert(doc_id, path.to_string());
    store.passwords.insert(doc_id, pw.to_string().into());

    assert_eq!(store.password_for_doc(doc_id), pw.as_bytes());
    assert_eq!(store.password_for_path(path), pw.as_bytes());
    assert_eq!(store.password_for_path("other_file.pdf"), b"");

    // Verify slash normalization and case tolerance
    store
        .paths
        .insert(doc_id, "C:\\folder\\file.pdf".to_string());
    assert_eq!(store.password_for_path("C:/folder/file.pdf"), pw.as_bytes());
    if cfg!(windows) {
        assert_eq!(
            store.password_for_path("c:\\FOLDER\\file.pdf"),
            pw.as_bytes()
        );
    }
}

#[test]
fn test_apply_redactions_multi_page_and_empty() {
    let mut builder = DocumentBuilder::new();
    builder.add_page(200.0, 200.0);
    builder.add_page(200.0, 200.0);
    let bytes = builder.build().expect("build pdf");

    let dir = tempfile::tempdir().expect("tempdir");
    let pdf_path = dir.path().join("redact_test.pdf");
    std::fs::write(&pdf_path, &bytes).expect("write");

    let mut store = DocumentStore::new(create_render_cache(10, 0));
    let doc_id = DocumentId(101);
    store
        .open_document(&pdf_path.to_string_lossy(), None, doc_id)
        .expect("open");

    // 1. Test empty redaction (passes through source bytes)
    let out_empty = dir.path().join("out_empty.pdf");
    let res_empty =
        store.apply_redactions(doc_id, &[], Some(out_empty.to_string_lossy().to_string()));
    assert!(res_empty.is_ok());
    let empty_bytes = std::fs::read(&out_empty).expect("read empty output");
    assert_eq!(empty_bytes, bytes);

    // 2. Test multi-page redaction
    let ann1 = Annotation {
        id: 1,
        page: 0,
        x: 10.0,
        y: 10.0,
        width: 50.0,
        height: 20.0,
        style: AnnotationStyle::Redact {
            color: "#000000".to_string(),
        },
    };
    let ann2 = Annotation {
        id: 2,
        page: 1,
        x: 20.0,
        y: 20.0,
        width: 40.0,
        height: 30.0,
        style: AnnotationStyle::Redact {
            color: "#000000".to_string(),
        },
    };
    let out_redacted = dir.path().join("out_redacted.pdf");
    let res_redacted = store.apply_redactions(
        doc_id,
        &[ann1, ann2],
        Some(out_redacted.to_string_lossy().to_string()),
    );
    assert!(res_redacted.is_ok());
    let redacted_bytes = std::fs::read(&out_redacted).expect("read redacted output");
    assert!(!redacted_bytes.is_empty());
    let reopened = PdfDocument::open(redacted_bytes).expect("reopen redacted");
    assert_eq!(reopened.page_count(), 2);
}

#[test]
fn test_inspect_pdf_geometry_zpdf() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture_pdf = manifest_dir.join("tests").join("test_document.pdf");
    if fixture_pdf.exists() {
        let geom = crate::ui_gpui::app_view::inspect_pdf_geometry(&fixture_pdf);
        assert!(geom.is_some());
        let (page_count, width, height) = geom.unwrap();
        assert!(page_count >= 1);
        assert!(width > 100.0);
        assert!(height > 100.0);
    }
}

#[test]
fn test_create_blank_document_is_tagged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out_pdf = dir.path().join("blank_tagged.pdf");
    let out_str = out_pdf.to_string_lossy().to_string();
    DocumentStore::create_blank_document(&out_str).expect("create_blank_document");

    let bytes = std::fs::read(&out_pdf).expect("read blank pdf");
    let doc = PdfDocument::open(bytes).expect("open blank pdf");
    assert_eq!(doc.page_count(), 1);
    assert!(
        doc.struct_tree().is_some(),
        "blank document created with TagSpec should carry a /StructTreeRoot"
    );
}

#[test]
fn test_apply_image_stamp_png_and_jpeg() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base_pdf = dir.path().join("base.pdf");
    DocumentStore::create_blank_document(&base_pdf.to_string_lossy()).expect("create blank");

    // 1. Create a small RGBA PNG with transparency
    let png_path = dir.path().join("stamp.png");
    let mut rgba = image::RgbaImage::new(4, 4);
    for (x, y, px) in rgba.enumerate_pixels_mut() {
        *px = image::Rgba([255, 0, 0, if (x + y) % 2 == 0 { 255 } else { 128 }]);
    }
    rgba.save(&png_path).expect("save png");

    // 2. Create a small RGB JPEG
    let jpg_path = dir.path().join("stamp.jpg");
    let rgb = image::RgbImage::from_pixel(4, 4, image::Rgb([0, 128, 255]));
    rgb.save(&jpg_path).expect("save jpg");

    let mut store = DocumentStore::new(create_render_cache(16, 16));
    let doc_id = DocumentId(1);
    store
        .load_document(&base_pdf.to_string_lossy(), None, doc_id)
        .expect("load base");

    let out_png_pdf = dir.path().join("stamped_png.pdf");
    store
        .apply_image_stamp(
            doc_id,
            0,
            &png_path.to_string_lossy(),
            40.0,
            40.0,
            100.0,
            100.0,
            &out_png_pdf.to_string_lossy(),
        )
        .expect("apply png stamp");
    let png_doc = PdfDocument::open(std::fs::read(&out_png_pdf).expect("read png pdf"))
        .expect("reopen png stamped pdf");
    assert_eq!(png_doc.page_count(), 1);

    let out_jpg_pdf = dir.path().join("stamped_jpg.pdf");
    store
        .apply_image_stamp(
            doc_id,
            0,
            &jpg_path.to_string_lossy(),
            40.0,
            40.0,
            100.0,
            100.0,
            &out_jpg_pdf.to_string_lossy(),
        )
        .expect("apply jpg stamp");
    let jpg_doc = PdfDocument::open(std::fs::read(&out_jpg_pdf).expect("read jpg pdf"))
        .expect("reopen jpg stamped pdf");
    assert_eq!(jpg_doc.page_count(), 1);
}

#[test]
fn test_register_font_pack_file_rejects_invalid_and_missing() {
    let err_ext = register_font_pack_file(std::path::Path::new("nonexistent.txt"), &["Alias"])
        .expect_err("unsupported extension must error");
    assert!(err_ext.to_string().contains("Unsupported font pack"));

    let err_missing = register_font_pack_file(std::path::Path::new("nonexistent.ttf"), &["Alias"])
        .expect_err("missing file must error");
    assert!(err_missing.to_string().contains("Failed to stat"));
}
