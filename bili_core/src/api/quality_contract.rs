use super::*;
use serde_json::json;

#[test]
fn catalog_keeps_requirements_descriptions_and_url_evidence_independent() {
    let raw = json!({"code":0,"data":{
        "accept_quality":[116,80,32,16,64],"accept_description":["1080P60","1080P","480P","360P","720P 准高清"],
        "support_formats":[
            {"quality":116,"new_description":"1080P 高码率","need_login":true,"need_vip":true},
            {"quality":80,"description":"1080P 高清","need_login":1,"need_vip":0},
            {"quality":32,"new_description":"480P 标清","need_login":false,"need_vip":false},
            {"quality":16,"new_description":"360P 流畅","codecs":["av01",null]}
        ],"dash":{"video":[
            {"id":80,"codecs":"hev1","width":1920,"height":1080},
            {"id":32,"codecs":"avc1","width":852,"height":480,"baseUrl":"https://v.bilivideo.com/video?token=synthetic-canary"}
        ]}
    }});
    let catalog = parse_catalog(part(), &raw).unwrap();
    assert_eq!(
        catalog
            .advertised
            .iter()
            .map(|entry| entry.label.as_str())
            .collect::<Vec<_>>(),
        [
            "1080P 高码率",
            "1080P 高清",
            "480P 标清",
            "360P 流畅",
            "720P 准高清"
        ]
    );
    assert_eq!(
        (
            catalog.advertised[0].requires_login,
            catalog.advertised[0].requires_vip
        ),
        (Some(true), Some(true))
    );
    assert_eq!(
        (
            catalog.advertised[1].requires_login,
            catalog.advertised[1].requires_vip
        ),
        (Some(true), Some(false))
    );
    assert!(!catalog.advertised[0].has_video_url);
    assert!(!catalog.advertised[1].has_video_url);
    assert!(catalog.advertised[2].has_video_url);
    assert_eq!(catalog.advertised[3].requires_login, None);
    assert_eq!(catalog.advertised[3].advertised_codecs, ["av01"]);
    assert_eq!(catalog.advertised[1].availability, Availability::Unknown);
    assert!(!catalog.representations.iter().any(|r| r.quality == 80));
    assert_eq!(
        catalog
            .representations
            .iter()
            .find(|r| r.quality == 32)
            .unwrap()
            .fps,
        None
    );
    assert!(!serde_json::to_string(&catalog)
        .unwrap()
        .contains("synthetic-canary"));
}

#[test]
fn known_description_wins_over_a_placeholder_for_the_same_advertised_quality() {
    let raw = json!({"code":0,"data":{
        "accept_quality":[116,80],"accept_description":["1080P60","1080P 高清"],
        "support_formats":[
            {"quality":116,"new_description":"1080P60 高码率"},
            {"quality":80}
        ]
    }});
    let catalog = parse_catalog(part(), &raw).unwrap();
    assert_eq!(catalog.advertised.len(), 2);
    let label = |id: u32| {
        catalog
            .advertised
            .iter()
            .find(|entry| entry.id == id)
            .unwrap()
            .label
            .as_str()
    };
    assert_eq!(label(80), "1080P 高清");
    assert_eq!(label(116), "1080P60 高码率");
}

#[test]
fn direct_stream_url_evidence_matches_the_returned_quality_without_a_usable_outer_quality() {
    for outer_quality in [
        None,
        Some(serde_json::Value::Null),
        Some(serde_json::Value::String("80".into())),
        Some(json!(0)),
        Some(json!(4_294_967_296u64)),
    ] {
        let mut data = json!({
            "support_formats":[{"quality":80,"description":"1080P 高清"}],
            "durl":[{"quality":80,"url":"https://v.bilivideo.com/video","size":1,"length":1000}]
        });
        if let Some(quality) = outer_quality {
            data["quality"] = quality;
        }
        let payload = json!({"code":0,"data":data});
        let catalog = parse_catalog(part(), &payload).unwrap();
        let video = catalog.representations.iter().find(|r| !r.audio).unwrap();
        assert_eq!((video.id, video.quality), (80, 80));
        let advertised = catalog.advertised.iter().find(|e| e.id == 80).unwrap();
        assert!(
            advertised.has_video_url,
            "outer quality {:?} must not hide the direct stream URL",
            payload["data"]["quality"]
        );
        assert_eq!(advertised.availability, Availability::Obtainable);
    }
}

#[test]
fn returned_lower_quality_address_is_not_evidence_for_the_requested_higher_quality() {
    let raw = json!({"code":0,"data":{"quality":32,
        "support_formats":[{"quality":116,"new_description":"1080P60"},{"quality":32,"new_description":"480P"}],
        "dash":{"video":[{"id":32,"baseUrl":"https://v.bilivideo.com/video"},{"id":116,"width":1920,"baseUrl":"https://evil.invalid/video"}]}
    }});
    let catalog = parse_catalog(part(), &raw).unwrap();
    assert!(!catalog.advertised[0].has_video_url);
    assert_eq!(catalog.advertised[0].availability, Availability::Unknown);
    let mut explicit = selection(part());
    explicit.quality = Some(116);
    assert_eq!(
        catalog.select(&explicit).unwrap_err().code,
        ErrorCode::Unavailable
    );
    assert!(catalog.advertised[1].has_video_url);
}

fn part() -> PartRef {
    let aid = Aid::new(7).unwrap();
    PartRef {
        content: ContentRef::Video(aid),
        aid,
        cid: Cid::new(8).unwrap(),
        episode: None,
    }
}

fn selection(part: PartRef) -> DownloadSelection {
    DownloadSelection {
        part,
        title: "fixture".into(),
        quality: None,
        video_representation: None,
        audio_representation: None,
        codec: None,
        dynamic_range: None,
        output: None,
        merge: MergePolicy::Automatic,
        sidecars: SidecarPolicy::default(),
        keep_temp: false,
    }
}

#[test]
fn obtainable_resolution_beats_a_higher_numeric_quality() {
    let payload = json!({"code":0,"data":{"dash":{"video":[
        {"id":120,"codecs":"avc","width":1920,"height":1080,"bandwidth":8000,"baseUrl":"https://v.bilivideo.com/1080"},
        {"id":80,"codecs":"avc","width":3840,"height":2160,"bandwidth":4000,"baseUrl":"https://v.bilivideo.com/4k"}
    ]},"support_formats":[{"quality":120,"new_description":"1080p"},{"quality":80,"new_description":"4K"}]}});
    let catalog = parse_catalog(part(), &payload).unwrap();
    let selected = catalog.select(&selection(part())).unwrap().0;
    assert_eq!(
        (selected.width, selected.height, selected.quality),
        (Some(3840), Some(2160), 80)
    );
}

#[test]
fn explicit_1080p_tier_preserves_cinemascope_dimensions_without_downgrading() {
    let payload = json!({"code":0,"data":{
        "support_formats":[
            {"quality":80,"new_description":"1080P"},
            {"quality":64,"new_description":"720P"}
        ],
        "dash":{"video":[
            {"id":80,"codecs":"avc1.640032","width":1920,"height":804,
             "frameRate":"24/1","bandwidth":6_000_000,
             "baseUrl":"https://v.bilivideo.com/cinemascope-1080"},
            {"id":64,"codecs":"avc1.64001F","width":1280,"height":536,
             "frameRate":"24/1","bandwidth":2_000_000,
             "baseUrl":"https://v.bilivideo.com/cinemascope-720"}
        ],"audio":[]}
    }});
    let mut catalog = parse_catalog(part(), &payload).unwrap();
    let mut choice = selection(part());
    choice.quality = Some(80);
    let (selected, audio) = catalog.select(&choice).unwrap();
    assert_eq!(
        catalog
            .advertised
            .iter()
            .find(|entry| entry.id == 80)
            .unwrap()
            .label,
        "1080P"
    );
    assert_eq!(
        (
            selected.quality,
            selected.width,
            selected.height,
            selected.codec.as_str()
        ),
        (80, Some(1920), Some(804), "avc1.640032")
    );
    assert_eq!(
        &selected,
        catalog
            .representations
            .iter()
            .find(|representation| representation.quality == 80)
            .unwrap()
    );
    assert!(audio.is_none());

    // Even with a usable lower tier, an absent explicit tier must fail.
    catalog
        .representations
        .retain(|representation| representation.quality != 80);
    assert_eq!(
        catalog.select(&choice).unwrap_err().code,
        ErrorCode::Unavailable
    );
    choice.quality = Some(64);
    assert_eq!(catalog.select(&choice).unwrap().0.quality, 64);
}

#[test]
fn repeated_numeric_id_across_codecs_requires_an_explicit_filter() {
    let payload = json!({"code":0,"data":{"dash":{"video":[
        {"id":80,"codecs":"avc","width":1920,"height":1080,"baseUrl":"https://v.bilivideo.com/avc"},
        {"id":80,"codecs":"hev","width":3840,"height":2160,"baseUrl":"https://v.bilivideo.com/hev"}
    ]},"support_formats":[{"quality":80,"new_description":"quality"}]}});
    let catalog = parse_catalog(part(), &payload).unwrap();
    let mut choice = selection(part());
    choice.quality = Some(80);
    choice.video_representation = Some(80);
    assert_eq!(
        catalog.select(&choice).unwrap_err().code,
        ErrorCode::InvalidInput
    );
    choice.codec = Some("hev".into());
    assert_eq!(catalog.select(&choice).unwrap().0.codec, "hev");
}
#[test]
fn catalog_keeps_distinct_representation_metadata_with_same_id_and_codec() {
    let payload = json!({"code":0,"data":{"dash":{"video":[
        {"id":80,"codecs":"avc","width":1920,"height":1080,"frameRate":"30/1","color":"BT.709","baseUrl":"https://v.bilivideo.com/30"},
        {"id":80,"codecs":"avc","width":1920,"height":1080,"frameRate":"60/1","color":"BT.2020","baseUrl":"https://v.bilivideo.com/60"}
    ]}}});
    let catalog = parse_catalog(part(), &payload).unwrap();
    let variants: Vec<_> = catalog
        .representations
        .iter()
        .filter(|rep| !rep.audio)
        .collect();
    assert_eq!(variants.len(), 2);
    assert_ne!(variants[0].fps, variants[1].fps);
    assert_ne!(variants[0].color, variants[1].color);
}
#[test]
fn automatic_selection_does_not_rank_unknown_dimensions_by_numeric_id() {
    let payload = json!({"code":0,"data":{"dash":{"video":[
        {"id":80,"codecs":"avc","bandwidth":100,"baseUrl":"https://v.bilivideo.com/avc"},
        {"id":64,"codecs":"hev","bandwidth":1000,"baseUrl":"https://v.bilivideo.com/hev"}
    ]}}});
    let catalog = parse_catalog(part(), &payload).unwrap();
    assert_eq!(
        catalog.select(&selection(part())).unwrap_err().code,
        ErrorCode::Unavailable
    );
    let mut choice = selection(part());
    choice.quality = Some(64);
    assert_eq!(catalog.select(&choice).unwrap().0.quality, 64);
}

#[test]
fn catalog_preserves_independent_fps_hdr_codec_and_unknown_access() {
    let payload = json!({"code":0,"data":{
        "quality":120,"support_formats":[{"quality":120,"new_description":"4K"},{"quality":125,"new_description":"unreturned"}],
        "dash":{"video":[{"id":120,"codecs":"av01","width":3840,"height":2160,"frameRate":"59.94","hdr_type":2,
                          "color":"BT.2020","bandwidth":9000,"baseUrl":"https://v.bilivideo.com/4k"}],
                "audio":[{"id":30280,"codecs":"mp4a.40.2","bandwidth":256000,"audio_sampling_rate":"48000",
                          "channels":2,"baseUrl":"https://a.bilivideo.com/audio"}]}
    }});
    let catalog = parse_catalog(part(), &payload).unwrap();
    let video = catalog.representations.iter().find(|r| !r.audio).unwrap();
    let audio = catalog.representations.iter().find(|r| r.audio).unwrap();
    assert_eq!(video.codec, "av01");
    assert_eq!(
        video.fps,
        Some(Rational {
            numerator: 5994,
            denominator: 100
        })
    );
    assert_eq!(video.dynamic_range.as_deref(), Some("2"));
    assert_eq!(video.color.as_deref(), Some("BT.2020"));
    assert_eq!(audio.sample_rate, Some(48000));
    assert_eq!(audio.channels, Some(2));
    assert_eq!(
        catalog
            .advertised
            .iter()
            .find(|q| q.id == 125)
            .unwrap()
            .availability,
        Availability::Unknown
    );
}

#[test]
fn all_direct_segments_keep_order_and_locators_redact_signed_urls() {
    let payload = json!({"code":0,"data":{"quality":80,"durl":[{"url":"https://upos-sz-mirror.bilivideo.com/first?token=secret","backupUrl":["https://upos-sz-mirror.bilivideo.com/alternate"],"size":11,"length":5000,"format":"mp4"},{"url":"https://upos-sz-mirror.bilivideo.com/second?token=secret","size":22,"length":3000,"format":"mp4"}]}});
    let catalog = parse_catalog(part(), &payload).unwrap();
    let video = catalog.representations.iter().find(|r| !r.audio).unwrap();
    assert_eq!(video.codec, "unknown");
    let (topology, locators) = parse_locators(&part(), video, None, &payload, false, true).unwrap();
    assert_eq!(topology, StreamTopology::Sequential);
    assert_eq!(locators.len(), 2);
    assert!(locators[0].url.path().ends_with("first"));
    assert!(locators[1].url.path().ends_with("second"));
    assert_eq!(locators[0].expected_size, Some(11));
    assert_eq!(locators[0].duration_ms, Some(5000));
    assert_eq!(locators[1].duration_ms, Some(3000));
    assert!(!format!("{:?}", locators[0]).contains("secret"));
    assert!(!locators[0]
        .allows(&Url::parse("https://user@upos-sz-mirror.bilivideo.com/third").unwrap()));
    assert!(
        !locators[0].allows(&Url::parse("https://upos-sz-mirror.bilivideo.com:444/third").unwrap())
    );
}
#[test]
fn selected_dash_representations_use_allowed_same_stream_backups() {
    let payload = json!({
        "code": 0,
        "data": {
            "support_formats": [
                {"quality": 127, "new_description": "4K"},
                {"quality": 80, "new_description": "1080p"}
            ],
            "dash": {
                "video": [
                    {
                        "id": 127,
                        "codecs": "avc",
                        "width": 3840,
                        "height": 2160,
                        "baseUrl": "https://xy.mcdn.bilivideo.cn:8082/video",
                        "backupUrl": [
                            "https://upos-sz-mirrorhwo1.bilivideo.com.attacker.invalid/video",
                            "https://upos-sz-mirrorhwo1.bilivideo.com/video?token=first",
                            "https://upos-sz-mirrorhw.bilivideo.com/video?token=second"
                        ]
                    },
                    {
                        "id": 80,
                        "codecs": "avc",
                        "width": 1920,
                        "height": 1080,
                        "baseUrl": "https://upos-sz-mirror.bilivideo.com/lower"
                    }
                ],
                "audio": [
                    {
                        "id": 30280,
                        "codecs": "aac",
                        "bandwidth": 192000,
                        "baseUrl": "https://w5u929t.edge.mountaintoys.cn:4483/audio",
                        "backupUrl": [
                            "https://upos-sz-mirrorbd.bilivideo.com.attacker.invalid/audio",
                            "https://upos-sz-mirrorbd.bilivideo.com/audio?token=first",
                            "https://upos-sz-mirrorbd2.bilivideo.com/audio?token=second"
                        ]
                    },
                    {
                        "id": 30232,
                        "codecs": "aac",
                        "bandwidth": 128000,
                        "baseUrl": "https://upos-sz-mirror.bilivideo.com/lower-audio"
                    }
                ]
            }
        }
    });
    let catalog = parse_catalog(part(), &payload).unwrap();
    let (video, audio) = catalog.select(&selection(part())).unwrap();
    assert_eq!(video.id, 127);
    assert_eq!(audio.as_ref().unwrap().id, 30280);

    let (topology, locators) =
        parse_locators(&part(), &video, audio.as_ref(), &payload, false, true).unwrap();
    assert_eq!(topology, StreamTopology::Dash);
    assert_eq!(locators.len(), 2);
    assert_eq!(
        locators
            .iter()
            .map(|locator| locator.url.host_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            "upos-sz-mirrorhwo1.bilivideo.com",
            "upos-sz-mirrorbd.bilivideo.com"
        ]
    );
    assert!(locators.iter().all(|locator| locator.url.port().is_none()));
}

#[test]
fn every_direct_segment_uses_an_allowed_backup_without_widening_hosts() {
    let payload = json!({
        "code": 0,
        "data": {
            "quality": 80,
            "durl": [
                {
                    "url": "https://untrusted.invalid:4483/first",
                    "backup_url": [
                        "https://upos-sz-mirror.bilivideo.com/first?token=first",
                        "https://another.invalid/first"
                    ],
                    "size": 11,
                    "length": 5000
                },
                {
                    "url": "https://upos-sz-mirror.bilivideo.cn:8082/second",
                    "backupUrl": [
                        "https://upos-sz-mirror.bilivideo.com/second?token=second"
                    ],
                    "size": 22,
                    "length": 3000
                }
            ]
        }
    });
    let catalog = parse_catalog(part(), &payload).unwrap();
    let video = catalog.representations.iter().find(|r| !r.audio).unwrap();
    assert!(catalog.advertised[0].has_video_url);
    let (_, locators) = parse_locators(&part(), video, None, &payload, false, true).unwrap();
    assert_eq!(
        locators
            .iter()
            .map(|locator| locator.url.path())
            .collect::<Vec<_>>(),
        vec!["/first", "/second"]
    );
    assert_eq!(locators[0].expected_size, Some(11));
    assert_eq!(locators[0].duration_ms, Some(5000));
    assert_eq!(locators[1].expected_size, Some(22));
    assert_eq!(locators[1].duration_ms, Some(3000));
}

#[test]
fn dash_segments_select_allowed_backups_independently() {
    let payload = json!({
        "code": 0,
        "data": {
            "dash": {
                "video": [{
                    "id": 80,
                    "codecs": "avc",
                    "width": 1920,
                    "height": 1080,
                    "segments": [
                        {
                            "baseUrl": "https://xy.mcdn.bilivideo.cn:8082/v0",
                            "backupUrl": ["https://upos-sz-mirror.bilivideo.com/v0?token=0"],
                            "size": 10,
                            "duration_ms": 4000
                        },
                        {
                            "baseUrl": "https://untrusted.invalid:4483/v1",
                            "backupUrl": ["https://upos-sz-mirror.bilivideo.com/v1?token=1"],
                            "size": 20,
                            "duration_ms": 6000
                        }
                    ]
                }],
                "audio": [{
                    "id": 30280,
                    "codecs": "aac",
                    "bandwidth": 128000,
                    "size": 30,
                    "baseUrl": "https://a.bilivideo.com/audio"
                }]
            }
        }
    });
    let catalog = parse_catalog(part(), &payload).unwrap();
    let video = catalog.representations.iter().find(|r| !r.audio).unwrap();
    let audio = catalog.representations.iter().find(|r| r.audio).unwrap();
    assert!(catalog.advertised[0].has_video_url);
    let (_, locators) = parse_locators(&part(), video, Some(audio), &payload, false, true).unwrap();
    assert_eq!(
        locators
            .iter()
            .map(|locator| locator.url.path())
            .collect::<Vec<_>>(),
        vec!["/v0", "/v1", "/audio"]
    );
    assert_eq!(
        locators.iter().map(|l| l.expected_size).collect::<Vec<_>>(),
        vec![Some(10), Some(20), Some(30)]
    );
    let (_, planned) = parse_locators(&part(), video, Some(audio), &payload, false, false).unwrap();
    assert_eq!(
        planned.iter().map(|l| l.expected_size).collect::<Vec<_>>(),
        vec![Some(10), Some(20), None]
    );
    assert_eq!(
        locators.iter().map(|l| l.duration_ms).collect::<Vec<_>>(),
        vec![Some(4000), Some(6000), None]
    );
}

#[test]
fn untrusted_backup_candidates_do_not_expand_the_stream_policy() {
    for backup in [
        "https://upos-sz-mirror.bilivideo.com.attacker.invalid/media",
        "https://attacker.invalid/media",
        "https://127.0.0.1/media",
        "http://upos-sz-mirror.bilivideo.com/media",
        "https://user@upos-sz-mirror.bilivideo.com/media",
        "https://upos-sz-mirror.bilivideo.com:444/media",
    ] {
        let payload = json!({
            "code": 0,
            "data": {
                "support_formats": [
                    {"quality": 127, "new_description": "4K"},
                    {"quality": 80, "new_description": "1080p"}
                ],
                "dash": {
                    "video": [
                        {
                            "id": 127,
                            "codecs": "avc",
                            "width": 3840,
                            "height": 2160,
                            "baseUrl": "https://bad.invalid:4483/high",
                            "backupUrl": [backup]
                        },
                        {
                            "id": 80,
                            "codecs": "avc",
                            "width": 1920,
                            "height": 1080,
                            "baseUrl": "https://upos-sz-mirror.bilivideo.com/lower"
                        }
                    ]
                }
            }
        });
        let catalog = parse_catalog(part(), &payload).unwrap();
        assert_eq!(catalog.select(&selection(part())).unwrap().0.id, 80);
        let mut strict = selection(part());
        strict.quality = Some(127);
        assert_eq!(
            catalog.select(&strict).unwrap_err().code,
            ErrorCode::Unavailable
        );

        let mut initial = payload.clone();
        initial["data"]["dash"]["video"][0]["baseUrl"] =
            json!("https://v.bilivideo.com/initial-4k");
        let prior = parse_catalog(part(), &initial)
            .unwrap()
            .select(&strict)
            .unwrap()
            .0;
        let error = parse_locators(&part(), &prior, None, &payload, false, true).unwrap_err();
        assert_eq!(error.operation, "stream host is not allowed");
        assert_eq!(error.code, ErrorCode::InvalidInput);
    }
}

#[test]
fn direct_stream_rechecks_every_segment_and_the_actually_returned_quality() {
    let initial = json!({"code":0,"data":{"quality":120,"accept_quality":[120,16],"durl":[
        {"url":"https://v.bilivideo.com/first"},{"url":"https://v.bilivideo.com/second"}
    ]}});
    let mut strict = selection(part());
    strict.quality = Some(120);
    let candidate = parse_catalog(part(), &initial)
        .unwrap()
        .select(&strict)
        .unwrap()
        .0;
    for (replacement, operation) in [
        (
            json!({"url":"bad-url-with-synthetic-canary"}),
            "stream URL malformed",
        ),
        (json!({}), "direct stream URL missing"),
    ] {
        let mut incomplete = initial.clone();
        incomplete["data"]["durl"][1] = replacement;
        let catalog = parse_catalog(part(), &incomplete).unwrap();
        assert!(!catalog.advertised[0].has_video_url);
        assert_eq!(
            catalog.select(&strict).unwrap_err().code,
            ErrorCode::Unavailable
        );
        let error =
            parse_locators(&part(), &candidate, None, &incomplete, false, false).unwrap_err();
        assert_eq!(error.operation, operation);
    }

    let mut lower_quality = initial;
    lower_quality["data"]["quality"] = json!(16);
    let catalog = parse_catalog(part(), &lower_quality).unwrap();
    assert!(!catalog.advertised[0].has_video_url);
    assert!(catalog.advertised[1].has_video_url);
    assert_eq!(catalog.select(&selection(part())).unwrap().0.quality, 16);
    let error =
        parse_locators(&part(), &candidate, None, &lower_quality, false, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::RepresentationChanged);
    assert_eq!(error.operation, "selected direct stream changed");

    lower_quality["data"]["durl"] = json!([]);
    let catalog = parse_catalog(part(), &lower_quality).unwrap();
    assert!(catalog.representations.is_empty());
    let error =
        parse_locators(&part(), &candidate, None, &lower_quality, false, false).unwrap_err();
    assert_eq!(error.code, ErrorCode::Unavailable);
    assert_eq!(error.operation, "no downloadable stream locator");
}

#[test]
fn dash_segment_lists_require_every_locator_even_if_the_track_has_a_base_url() {
    let initial = json!({"code":0,"data":{"accept_quality":[16],"dash":{"video":[{
        "id":16,"baseUrl":"https://v.bilivideo.com/whole",
        "segments":[{"url":"https://v.bilivideo.com/first"},{"url":"https://v.bilivideo.com/second"}]
    }]}}});
    let candidate = parse_catalog(part(), &initial)
        .unwrap()
        .select(&selection(part()))
        .unwrap()
        .0;
    for (segments, operation) in [
        (json!([]), "DASH stream has no segments"),
        (
            json!([{"url":"https://v.bilivideo.com/first"}, {}]),
            "DASH segment URL missing",
        ),
    ] {
        let mut incomplete = initial.clone();
        incomplete["data"]["dash"]["video"][0]["segments"] = segments;
        let catalog = parse_catalog(part(), &incomplete).unwrap();
        assert!(!catalog.advertised[0].has_video_url);
        assert!(catalog.representations.is_empty());
        let error =
            parse_locators(&part(), &candidate, None, &incomplete, false, false).unwrap_err();
        assert_eq!(error.operation, operation);
    }
}

#[test]
fn dash_duplicates_use_the_usable_copy_of_the_exact_representation() {
    let raw = json!({"code":0,"data":{"dash":{"video":[
        {"id":16,"baseUrl":"https://untrusted.invalid/video"},
        {"id":16,"baseUrl":"https://v.bilivideo.com/video"}
    ]}}});
    let catalog = parse_catalog(part(), &raw).unwrap();
    let video = catalog.select(&selection(part())).unwrap().0;
    let (_, locators) = parse_locators(&part(), &video, None, &raw, false, false).unwrap();
    assert_eq!(locators.len(), 1);
    assert_eq!(locators[0].url.host_str(), Some("v.bilivideo.com"));
}

#[test]
fn dash_locators_are_video_then_audio_and_preserve_segments() {
    let payload = json!({"code":0,"data":{"dash":{"video":[{"id":80,"codecs":"avc","width":1280,"height":720,"segments":[{"baseUrl":"https://v.bilivideo.com/v0","size":1,"duration_ms":4000},{"baseUrl":"https://v.bilivideo.com/v1","size":2,"duration_ms":6000}]}],"audio":[{"id":30280,"codecs":"aac","bandwidth":100,"segments":[{"baseUrl":"https://a.bilivideo.com/a0","size":3}]}]}}});
    let catalog = parse_catalog(part(), &payload).unwrap();
    let video = catalog.representations.iter().find(|r| !r.audio).unwrap();
    let audio = catalog.representations.iter().find(|r| r.audio).unwrap();
    let (_, locators) = parse_locators(&part(), video, Some(audio), &payload, false, true).unwrap();
    assert_eq!(
        locators.iter().map(|l| l.url.path()).collect::<Vec<_>>(),
        vec!["/v0", "/v1", "/a0"]
    );
    assert_eq!(
        locators.iter().map(|l| l.duration_ms).collect::<Vec<_>>(),
        vec![Some(4000), Some(6000), None]
    );
}

#[test]
fn pgc_playurl_trial_is_not_obtainable_but_explicit_trailer_is() {
    let aid = Aid::new(71).unwrap();
    let episode = EpisodeId::new(72).unwrap();
    let part = PartRef {
        content: ContentRef::Episode(episode),
        aid,
        cid: Cid::new(73).unwrap(),
        episode: Some(episode),
    };
    let payload = json!({"code":0,"result":{"play_video_type":"preview","video_info":{"support_formats":[{"quality":80,"new_description":"1080p"}],"dash":{"video":[{"id":80,"codecs":"avc1","width":1920,"height":1080,"frame_rate":"30/1","baseUrl":"https://v.bilivideo.com/video"}],"audio":[{"id":30280,"codecs":"aac","bandwidth":128000,"baseUrl":"https://a.bilivideo.com/audio"}],"flac":{"audio":{"id":30251,"codecs":"flac","bandwidth":500000,"baseUrl":"https://a.bilivideo.com/flac"}}}}}});
    let mut catalog = parse_catalog(part.clone(), &payload).unwrap();
    assert!(catalog.preview);
    assert_eq!(
        catalog.advertised[0].availability,
        Availability::PreviewOnly
    );
    assert_eq!(select_audio(&catalog, None).unwrap().unwrap().id, 30251);
    let mut choice = selection(part);
    assert_eq!(
        catalog.select(&choice).unwrap_err().code,
        ErrorCode::Unavailable
    );
    allow_explicit_trailer(&mut catalog, true);
    assert!(!catalog.preview);
    choice.audio_representation = Some(30251);
    let (video, audio) = catalog.select(&choice).unwrap();
    assert_eq!(
        video.fps,
        Some(Rational {
            numerator: 30,
            denominator: 1
        })
    );
    assert_eq!(audio.unwrap().codec, "flac");
}

#[tokio::test]
async fn dash_plan_recovers_audio_from_the_selected_quality_response() {
    let episode = EpisodeId::new(72).unwrap();
    let part = PartRef {
        content: ContentRef::Episode(episode),
        aid: Aid::new(71).unwrap(),
        cid: Cid::new(73).unwrap(),
        episode: Some(episode),
    };
    let video_80 = json!({"id":80,"baseUrl":"https://v.bilivideo.com/1080"});
    let video_64 = json!({"id":64,"baseUrl":"https://v.bilivideo.com/720"});
    let video_32 = json!({"id":32,"baseUrl":"https://v.bilivideo.com/480"});
    let season = json!({"code":0,"result":{
        "season_id":70,"title":"Fixture","type":1,
        "episodes":[{"id":72,"aid":71,"cid":73,"title":"1","is_preview":false}]
    }});
    let playurl = |qn: &str, dash: Value| {
        json!({
            "path":"/pgc/player/web/v2/playurl",
            "query":{"ep_id":"72","qn":qn,"fnval":"12240","fourk":"1"},
            "body":{"code":0,"result":{"video_info":{"dash":dash}}}
        })
    };
    let replay = json!({"schema_version":1,"responses":[
        {"path":"/pgc/view/web/season","query":{"ep_id":"72"},"body":season},
        playurl("127", json!({"video":[video_80,video_64,video_32]})),
        playurl("80", json!({
            "video":[video_80],
            "audio":[
                {"id":30280,"bandwidth":128000,"baseUrl":"https://a.bilivideo.com/audio"},
                {"id":30232,"bandwidth":64000,"baseUrl":"https://a.bilivideo.com/audio-low"}
            ]
        })),
        playurl("64", json!({"video":[video_64]})),
        playurl("32", json!({
            "video":[video_32],
            "audio":[{"id":"bad","baseUrl":"https://a.bilivideo.com/audio"}]
        }))
    ]});
    let root = tempfile::tempdir().unwrap();
    let replay_path = root.path().join("replay.json");
    std::fs::write(&replay_path, serde_json::to_vec(&replay).unwrap()).unwrap();
    let api = Api::new(
        reqwest::Client::new(),
        Arc::new(RwLock::new(CredentialJar::default())),
        Arc::new(Semaphore::new(1)),
        RetryPolicy::default(),
    )
    .with_replay(Some(OfflineApiReplay::load(&replay_path).unwrap()));

    let mut choice = selection(part);
    choice.quality = Some(80);
    let plan = api.plan(choice.clone(), root.path()).await.unwrap();
    assert_eq!(plan.topology, StreamTopology::Dash);
    assert_eq!(plan.audio.as_ref().unwrap().id, 30280);
    assert_eq!(plan.segments.len(), 2);
    let locators = api.locators(&plan).await.unwrap();
    assert_eq!(
        locators.iter().map(|l| l.url.path()).collect::<Vec<_>>(),
        ["/1080", "/audio"]
    );

    choice.audio_representation = Some(30232);
    let plan = api.plan(choice.clone(), root.path()).await.unwrap();
    assert_eq!(plan.audio.unwrap().id, 30232);

    choice.audio_representation = Some(30251);
    let error = api.plan(choice.clone(), root.path()).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Unavailable);
    assert_eq!(
        error.operation,
        "requested audio representation unavailable"
    );

    choice.audio_representation = None;
    choice.quality = Some(32);
    let error = api.plan(choice.clone(), root.path()).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Unavailable);
    assert_eq!(error.operation, "audio stream available but not selectable");

    choice.quality = Some(64);
    let plan = api.plan(choice, root.path()).await.unwrap();
    assert_eq!(plan.topology, StreamTopology::Dash);
    assert!(plan.audio.is_none());
}

#[test]
fn plan_fingerprint_tracks_media_not_presentation_or_delivery_policy() {
    let media = part();
    let video = RepresentationKey {
        part: media.clone(),
        id: 80,
        quality: 80,
        codec: "avc".into(),
        width: Some(1920),
        height: Some(1080),
        fps: None,
        dynamic_range: None,
        color: None,
        bandwidth: 100,
        audio: false,
        sample_rate: None,
        channels: None,
        language: None,
    };
    let mut plan = StreamPlan {
        schema_version: 1,
        fingerprint: String::new(),
        part: media.clone(),
        title: "first".into(),
        video: video.clone(),
        audio: None,
        topology: StreamTopology::Direct,
        segments: vec![SegmentIdentity {
            ordinal: 0,
            size: Some(100),
            duration_ms: Some(5000),
        }],
        destination: "/tmp/first.mp4".into(),
        merge: MergePolicy::Automatic,
        sidecars: SidecarPolicy::default(),
        keep_temp: false,
        catalog_revision: 1,
        context: None,
    };
    let original = plan_fingerprint(&plan).unwrap();
    plan.title = "renamed".into();
    plan.destination = "/tmp/elsewhere.MP4".into();
    plan.merge = MergePolicy::Manual;
    plan.sidecars = SidecarPolicy {
        subtitles: SubtitleSelection::All,
        danmaku: true,
        ..SidecarPolicy::default()
    };
    plan.keep_temp = true;
    plan.catalog_revision = 999;
    assert_eq!(plan_fingerprint(&plan).unwrap(), original);
    plan.video.width = Some(3840);
    assert_ne!(plan_fingerprint(&plan).unwrap(), original);
    plan.video = video;
    plan.audio = Some(RepresentationKey {
        part: media,
        id: 30280,
        quality: 30280,
        codec: "aac".into(),
        width: None,
        height: None,
        fps: None,
        dynamic_range: None,
        color: None,
        bandwidth: 128000,
        audio: true,
        sample_rate: Some(48000),
        channels: Some(2),
        language: None,
    });
    assert_ne!(plan_fingerprint(&plan).unwrap(), original);
    plan.destination = "/tmp/no-container".into();
    assert_eq!(
        plan_fingerprint(&plan).unwrap_err().code,
        ErrorCode::InvalidInput
    );
}
#[test]
fn cover_validation_decodes_supported_bytes_and_reports_their_real_mime() {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    assert_eq!(validate_image(png.get_ref()).unwrap(), "image/png");
    assert!(validate_image(b"not an image").is_err());
}
#[test]
fn playurl_data_result_label_does_not_hide_top_level_dash() {
    let payload = json!({"code":0,"data":{
        "result":"suee",
        "quality":80,
        "support_formats":[{"quality":80,"new_description":"720p"}],
        "dash":{"video":[{"id":80,"codecs":"avc1","width":1280,"height":720,"bandwidth":1_000_000,
                          "baseUrl":"https://v.bilivideo.com/video"}]}
    }});
    let catalog = parse_catalog(part(), &payload).unwrap();
    assert_eq!(catalog.representations.len(), 1);
    assert_eq!(catalog.representations[0].quality, 80);
    assert_eq!(
        (
            catalog.representations[0].width,
            catalog.representations[0].height
        ),
        (Some(1280), Some(720))
    );
}
