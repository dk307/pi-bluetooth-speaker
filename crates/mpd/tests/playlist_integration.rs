//! Integration tests for MPD saved-playlist domain types, mock backend, and
//! the live TCP `listplaylists`/`listplaylistinfo`/`load`+`play` protocol.

use std::time::Duration;

use speaker_mpd::{
    MpdDevice, MpdHost, MpdMockCommand, MpdPort, PlaylistEntry, PlaylistName, PlaylistSummary,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

#[test]
fn invalid_playlist_name_error_summary_is_single_line_for_structured_logs() {
    let err = PlaylistName::new("bad\nname").expect_err("newline in name is rejected");
    assert!(
        !err.summary().contains('\n'),
        "summary() must stay single-line when used as a tracing field"
    );
}

#[test]
fn playlist_name_validation_enforces_domain_invariants() {
    PlaylistName::new("bollywood").unwrap();
    PlaylistName::new("stream_art_test.m3u").unwrap();
    PlaylistName::new("Radio Hits").unwrap();

    for invalid in [
        "",
        "   ",
        "bad\nname",
        "ctrl\u{0}name",
        "path/to",
        "back\\slash",
        ".",
        "..",
    ] {
        let err = PlaylistName::new(invalid).unwrap_err();
        assert!(
            err.is_protocol_error(),
            "expected protocol error for {invalid:?}"
        );
    }

    assert_eq!(
        PlaylistName::try_from(String::from("jazz"))
            .unwrap()
            .as_str(),
        "jazz"
    );
    assert_eq!(PlaylistName::try_from("jazz").unwrap().to_string(), "jazz");
}

#[test]
fn display_name_derivation_formats_playlist_labels() {
    let cases: &[(&str, &str)] = &[
        ("bollywood.m3u", "Bollywood"),
        ("stream_art_test.m3u", "Stream Art Test"),
        ("stream-art-test.m3u8", "Stream Art Test"),
        ("MyMix.m3u", "MyMix"),
        ("jazz", "Jazz"),
        ("radio 24_7.m3u", "Radio 24 7"),
        ("  spaced_out.m3u ", "Spaced Out"),
    ];
    for (raw, expected) in cases {
        let summary = PlaylistSummary::new(*raw, None::<String>).unwrap();
        assert_eq!(summary.display_name(), *expected, "raw name: {raw:?}");
    }

    // An empty or separator-only stem falls back to the raw name so a valid
    // playlist file never renders as a blank row label (M-NONEMPTY-LABELS).
    for raw in [".m3u", "---.m3u", "___.m3u", "...m3u", " - .m3u"] {
        let summary = PlaylistSummary::new(raw, None::<String>).unwrap();
        assert_eq!(
            summary.display_name(),
            raw.trim(),
            "separator-only stem must fall back to the trimmed raw name: {raw:?}"
        );
    }
}

#[test]
fn playlist_summary_and_entry_accessors_expose_station_fields() {
    let summary = PlaylistSummary::new("bollywood.m3u", Some("2026-11-27T05:10:28Z")).unwrap();
    assert_eq!(summary.name().as_str(), "bollywood.m3u");
    assert_eq!(summary.display_name(), "Bollywood");
    assert_eq!(summary.last_modified(), Some("2026-11-27T05:10:28Z"));

    let entry = PlaylistEntry::new(
        "http://stream.zeno.fm/8ty8szwpwfeuv",
        Some("Hits Of Bollywood"),
        None,
        3,
    );
    assert_eq!(entry.title(), Some("Hits Of Bollywood"));
    assert_eq!(entry.uri(), "http://stream.zeno.fm/8ty8szwpwfeuv");
    assert_eq!(entry.duration(), None);
    assert_eq!(entry.index(), 3);

    let timed = PlaylistEntry::new(
        "http://example.com/a",
        None::<&str>,
        Some(Duration::from_secs(90)),
        0,
    );
    assert_eq!(timed.title(), None);
    assert_eq!(timed.duration(), Some(Duration::from_secs(90)));
}

#[tokio::test]
async fn mock_backend_lists_playlists_and_entries_with_command_recording() {
    let (mpd, mock) = MpdDevice::new_mocked();

    // Default mock: no playlists, exactly like an empty MPD playlist directory.
    assert_eq!(
        mpd.list_playlists().await.unwrap(),
        [] as [PlaylistSummary; 0]
    );

    mock.set_playlists(vec![
        PlaylistSummary::new("bollywood.m3u", Some("2026-11-27T05:10:28Z")).unwrap(),
        PlaylistSummary::new("stream_art_test.m3u", Some("2026-11-28T05:20:39Z")).unwrap(),
    ]);
    let lists = mpd.list_playlists().await.unwrap();
    assert_eq!(lists.len(), 2);
    assert_eq!(lists[0].display_name(), "Bollywood");
    assert_eq!(lists[1].display_name(), "Stream Art Test");

    let bollywood = PlaylistName::new("bollywood.m3u").unwrap();
    mock.set_playlist_entries(
        &bollywood,
        vec![
            PlaylistEntry::new(
                "http://stream.zeno.fm/8ty8szwpwfeuv",
                Some("Hits Of Bollywood"),
                None,
                0,
            ),
            PlaylistEntry::new(
                "https://drive.uber.radio/uber/bollywood2010s/icecast.audio",
                Some("Bollywood 2010's"),
                None,
                1,
            ),
        ],
    );
    let entries = mpd.list_playlist(&bollywood).await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].title(), Some("Hits Of Bollywood"));
    assert_eq!(entries[1].index(), 1);

    let recorded = mock.commands();
    assert!(recorded.contains(&MpdMockCommand::ListPlaylists));
    assert!(recorded.contains(&MpdMockCommand::ListPlaylist("bollywood.m3u".into())));
}

#[tokio::test]
async fn station_counts_are_probed_in_one_batched_command() {
    let (mpd, mock) = MpdDevice::new_mocked();
    let first = PlaylistName::new("bollywood.m3u").unwrap();
    let second = PlaylistName::new("stream_art_test.m3u").unwrap();
    mock.set_playlists(vec![
        PlaylistSummary::new("bollywood.m3u", None::<String>).unwrap(),
        PlaylistSummary::new("stream_art_test.m3u", None::<String>).unwrap(),
    ]);
    mock.set_playlist_entries(
        &first,
        vec![
            PlaylistEntry::new("http://a.example/1", Option::<&str>::None, None, 0),
            PlaylistEntry::new("http://a.example/2", Option::<&str>::None, None, 1),
        ],
    );
    mock.set_playlist_entries(
        &second,
        vec![PlaylistEntry::new(
            "http://b.example/1",
            Option::<&str>::None,
            None,
            0,
        )],
    );

    let counts = mpd
        .list_playlist_counts(&[first, second])
        .await
        .expect("batched count probe");
    assert_eq!(counts, vec![2, 1]);
    let recorded = mock.commands();
    assert_eq!(
        recorded
            .iter()
            .filter(|c| matches!(c, MpdMockCommand::ListPlaylistCounts(_)))
            .count(),
        1,
        "a single command list must replace P sequential probes"
    );
    assert!(
        !recorded
            .iter()
            .any(|c| matches!(c, MpdMockCommand::ListPlaylist(_))),
        "no per-playlist probe may remain"
    );
}

#[tokio::test]
async fn mock_backend_fails_symmetrically_for_unknown_playlists_and_indexes() {
    let (mpd, mock) = MpdDevice::new_mocked();
    let known = PlaylistName::new("bollywood").unwrap();
    let unknown = PlaylistName::new("nosuch").unwrap();
    mock.set_playlists(vec![
        PlaylistSummary::new("bollywood", None::<String>).unwrap(),
    ]);

    // Unknown playlist: both listing and loading fail like real MPD's
    // `ACK ... No such playlist`.
    let missing_err = mpd.list_playlist(&unknown).await.unwrap_err();
    assert!(missing_err.is_command_failed());
    assert!(missing_err.to_string().contains("No such playlist"));

    // Listed playlist without configured entries lists as empty.
    assert_eq!(
        mpd.list_playlist(&known).await.unwrap(),
        [] as [PlaylistEntry; 0]
    );

    let load_err = mpd.play_playlist_at(&unknown, 0).await.unwrap_err();
    assert!(load_err.is_command_failed());
    assert!(load_err.to_string().contains("No such playlist"));

    // A listed playlist without configured entries is empty: every index is
    // out of range, just like on real MPD (mock fidelity).
    let empty_err = mpd.play_playlist_at(&known, 0).await.unwrap_err();
    assert!(empty_err.is_command_failed());
    assert!(empty_err.to_string().contains("Bad song index"));

    // With one configured entry, index 1 is out of range (`Bad song index`)
    // while index 0 succeeds and is recorded as the replace sequence.
    mock.set_playlist_entries(
        &known,
        vec![PlaylistEntry::new("http://a", Some("A"), None, 0)],
    );
    let index_err = mpd.play_playlist_at(&known, 1).await.unwrap_err();
    assert!(index_err.is_command_failed());
    assert!(index_err.to_string().contains("Bad song index"));

    mock.clear_commands();
    mpd.play_playlist_at(&known, 0).await.unwrap();
    assert_eq!(
        mock.commands(),
        vec![MpdMockCommand::PlayPlaylistAt {
            name: "bollywood".into(),
            index: 0,
        }]
    );

    // Fault injection covers the new command paths.
    mock.inject_fault("injected failure");
    assert!(mpd.list_playlists().await.unwrap_err().is_protocol_error());
    assert!(
        mpd.list_playlist(&known)
            .await
            .unwrap_err()
            .is_protocol_error()
    );
    assert!(
        mpd.play_playlist_at(&known, 0)
            .await
            .unwrap_err()
            .is_protocol_error()
    );
    mock.clear_fault();
    mpd.play_playlist_at(&known, 0).await.unwrap();
}

/// Minimal fake MPD server: greets, replays `handler` per line, and understands
/// `command_list_ok_begin`/`command_list_end` framing used by `play_playlist_at`.
async fn spawn_fake_mpd_server(
    handler: impl Fn(String) -> String + Send + Sync + 'static,
) -> MpdPort {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = std::sync::Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let handler = std::sync::Arc::clone(&handler);
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                if writer.write_all(b"OK MPD 0.24.0\n").await.is_err() {
                    return;
                }
                let mut lines = BufReader::new(reader).lines();
                let mut idling = false;
                let mut in_list = false;
                let mut list_buf = String::new();
                while let Ok(Some(line)) = lines.next_line().await {
                    if line == "idle" {
                        idling = true;
                        continue;
                    }
                    if line == "noidle" {
                        if idling {
                            idling = false;
                            if writer.write_all(b"OK\n").await.is_err() {
                                break;
                            }
                        }
                        continue;
                    }
                    if line == "command_list_ok_begin" {
                        in_list = true;
                        list_buf.clear();
                        continue;
                    }
                    if line == "command_list_end" {
                        in_list = false;
                        list_buf.push_str("OK\n");
                        if writer.write_all(list_buf.as_bytes()).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    let reply = handler(line);
                    if in_list {
                        list_buf.push_str(&reply);
                        list_buf.push_str("list_OK\n");
                    } else {
                        let out = if reply.ends_with("OK\n") || reply.starts_with("ACK ") {
                            reply
                        } else {
                            format!("{reply}OK\n")
                        };
                        if writer.write_all(out.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                }
            });
        }
    });

    MpdPort::new(port).unwrap()
}

#[tokio::test]
async fn tcp_backend_sends_playlist_commands_and_parses_responses() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_srv = std::sync::Arc::clone(&seen);

    let port = spawn_fake_mpd_server(move |cmd| {
        seen_srv.lock().unwrap().push(cmd.clone());
        match cmd.as_str() {
            "listplaylists" => concat!(
                "playlist: bollywood\n",
                "Last-Modified: 2026-11-27T05:10:28Z\n",
                "playlist: stream_art_test\n",
                "Last-Modified: 2026-11-28T05:20:39Z\n",
            )
            .to_string(),
            "listplaylistinfo bollywood" => concat!(
                "file: http://stream.zeno.fm/8ty8szwpwfeuv\n",
                "Name: Hits Of Bollywood\n",
                "Time: 0\n",
                "duration: 0.000\n",
                "file: https://drive.uber.radio/uber/bollywood2010s/icecast.audio\n",
                "Name: Bollywood 2010's\n",
                "Time: 0\n",
                "duration: 0.000\n",
            )
            .to_string(),
            "listplaylistinfo stream_art_test" => concat!(
                "file: http://stream.example/station\n",
                "Name: Station A\n",
                "Time: 0\n",
                "duration: 0.000\n",
            )
            .to_string(),
            "listplaylistinfo nosuch" => {
                "ACK [50@0] {listplaylistinfo} No such playlist\n".to_string()
            }
            "clear" | "play 0" | "play 1" => String::new(),
            other if other.starts_with("load ") => String::new(),
            _ => String::new(),
        }
    })
    .await;

    let mpd =
        MpdDevice::with_endpoint(MpdHost::default(), port).with_timeout(Duration::from_secs(5));

    let lists = mpd.list_playlists().await.unwrap();
    assert_eq!(lists.len(), 2, "seen: {:?}", seen.lock().unwrap().clone());
    assert_eq!(lists[0].name().as_str(), "bollywood");
    assert_eq!(lists[0].display_name(), "Bollywood");
    assert_eq!(lists[0].last_modified(), Some("2026-11-27T05:10:28Z"));
    assert_eq!(lists[1].display_name(), "Stream Art Test");

    let entries = mpd
        .list_playlist(&PlaylistName::new("bollywood").unwrap())
        .await
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].title(), Some("Hits Of Bollywood"));
    assert_eq!(entries[0].uri(), "http://stream.zeno.fm/8ty8szwpwfeuv");
    // Live radio entries (`Time: 0` / `duration: 0.000`) expose `None`, not zero.
    assert_eq!(entries[0].duration(), None);
    assert_eq!(entries[1].title(), Some("Bollywood 2010's"));
    assert_eq!(entries[1].index(), 1);

    let missing_err = mpd
        .list_playlist(&PlaylistName::new("nosuch").unwrap())
        .await
        .unwrap_err();
    assert!(missing_err.is_command_failed());

    // Batched level-0 count probe: one `command_list_ok_begin` round trip with
    // one `listplaylistinfo` per playlist and `list_OK` framing per reply.
    let names = [
        PlaylistName::new("bollywood").unwrap(),
        PlaylistName::new("stream_art_test").unwrap(),
    ];
    assert_eq!(
        mpd.list_playlist_counts(&names).await.unwrap(),
        vec![2, 1],
        "per-list lengths survive the TCP command-list framing"
    );

    // Replace-mode start: `clear` + `load <name>` + `play <index>` in one command list.
    mpd.play_playlist_at(&PlaylistName::new("bollywood").unwrap(), 1)
        .await
        .unwrap();

    let recorded = seen.lock().unwrap().clone();
    assert!(recorded.contains(&"listplaylists".to_string()));
    assert!(recorded.contains(&"listplaylistinfo bollywood".to_string()));
    assert!(recorded.contains(&"listplaylistinfo stream_art_test".to_string()));
    assert!(recorded.contains(&"listplaylistinfo nosuch".to_string()));
    assert!(recorded.contains(&"clear".to_string()));
    assert!(recorded.contains(&"load bollywood".to_string()));
    assert!(recorded.contains(&"play 1".to_string()));
}

#[tokio::test]
async fn tcp_backend_retries_queries_after_connection_close_and_skips_invalid_names() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = MpdPort::new(listener.local_addr().unwrap().port()).unwrap();
    let conn_num = std::sync::Arc::new(AtomicUsize::new(0));
    let conn_num_srv = std::sync::Arc::clone(&conn_num);

    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let n = conn_num_srv.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let (reader, mut writer) = socket.into_split();
                if writer.write_all(b"OK MPD 0.24.0\n").await.is_err() {
                    return;
                }
                let mut lines = BufReader::new(reader).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let cmd = line.trim();
                    if cmd == "idle" {
                        continue;
                    }
                    if cmd == "noidle" {
                        let _ = writer.write_all(b"OK\n").await;
                        continue;
                    }
                    // Connection 0: drop on the first query to exercise the
                    // `exec_query` ConnectionClosed retry path.
                    if n == 0 {
                        return;
                    }
                    // Connection 1: respond with one valid and one invalid
                    // (path separator) playlist name; the invalid one must be
                    // skipped without failing the whole listing.
                    let body = if cmd == "listplaylists" {
                        concat!(
                            "playlist: bollywood\n",
                            "Last-Modified: 2026-11-27T05:10:28Z\n",
                            "playlist: bad/name\n",
                            "Last-Modified: 2026-01-01T00:00:00Z\n",
                        )
                    } else {
                        ""
                    };
                    if writer
                        .write_all(format!("{body}OK\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
    });

    let mpd =
        MpdDevice::with_endpoint(MpdHost::default(), port).with_timeout(Duration::from_secs(5));
    let lists = mpd.list_playlists().await.unwrap();
    assert_eq!(lists.len(), 1, "invalid names must be skipped, not fatal");
    assert_eq!(lists[0].name().as_str(), "bollywood");
    assert!(conn_num.load(Ordering::SeqCst) >= 2, "expected a reconnect");
}
