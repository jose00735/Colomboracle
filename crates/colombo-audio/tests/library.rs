use colombo_audio::{Library, Source, VideoMeta, ffmpeg, sample};

/// A few silent MPEG-1 Layer III frames: enough to look like an MP3 and take ID3 tags.
fn fake_mp3() -> Vec<u8> {
    let mut v = Vec::new();
    for _ in 0..8 {
        v.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
        v.extend(std::iter::repeat_n(0u8, 413));
    }
    v
}

fn meta(id: &str, course: &str, module: &str, video: &str) -> VideoMeta {
    VideoMeta { media_id: id.into(), course: course.into(), module: module.into(), video: video.into(), page_url: format!("https://mylearn.oracle.com/x/{id}") }
}

#[test]
fn manual_mp3_is_named_tagged_and_indexed() {
    let d = tempfile::tempdir().unwrap();
    let lib = Library::open(d.path()).unwrap();
    let m = meta("bc:1", "Oracle Agentic AI Foundations", "2. Introduction to AI Agents", "Module Intro");
    let e = lib.add_mp3_bytes(&m, &fake_mp3(), Source::Manual).unwrap();
    assert_eq!(e.file, "Oracle Agentic AI Foundations/Oracle Agentic AI Foundations - 2. Introduction to AI Agents - Module Intro.mp3");
    let (_, path) = lib.get("bc:1").unwrap().unwrap();
    assert!(path.is_file());
    assert_eq!(Library::media_id_in(&path).as_deref(), Some("bc:1"), "the MP3 itself carries the video id");
    assert_eq!(e.source, Source::Manual);
}

#[test]
fn rejects_non_mp3() {
    let d = tempfile::tempdir().unwrap();
    let lib = Library::open(d.path()).unwrap();
    assert!(lib.add_mp3_bytes(&meta("bc:1", "C", "M", "V"), b"<html>nope</html>", Source::Manual).is_err());
    assert!(lib.list().unwrap().is_empty());
}

#[test]
fn replacing_a_videos_audio_keeps_one_file() {
    let d = tempfile::tempdir().unwrap();
    let lib = Library::open(d.path()).unwrap();
    let m = meta("bc:1", "C", "M", "V");
    lib.add_mp3_bytes(&m, &fake_mp3(), Source::Manual).unwrap();
    let mut renamed = m.clone();
    renamed.video = "V renamed".into();
    lib.add_mp3_bytes(&renamed, &fake_mp3(), Source::Manual).unwrap();
    assert_eq!(lib.list().unwrap().len(), 1);
    let files: Vec<_> = std::fs::read_dir(d.path().join("C")).unwrap().collect();
    assert_eq!(files.len(), 1, "old file removed");
}

#[test]
fn same_name_different_video_gets_suffix() {
    let d = tempfile::tempdir().unwrap();
    let lib = Library::open(d.path()).unwrap();
    lib.add_mp3_bytes(&meta("bc:1", "C", "M", "Demo"), &fake_mp3(), Source::Manual).unwrap();
    let e2 = lib.add_mp3_bytes(&meta("bc:2", "C", "M", "Demo"), &fake_mp3(), Source::Manual).unwrap();
    assert_eq!(e2.file, "C/C - M - Demo (2).mp3");
}

#[test]
fn export_all_or_one_course_and_import_elsewhere() {
    let d = tempfile::tempdir().unwrap();
    let lib = Library::open(d.path().join("pc1")).unwrap();
    lib.add_mp3_bytes(&meta("bc:1", "Course A", "1. Intro", "Hello"), &fake_mp3(), Source::Manual).unwrap();
    lib.add_mp3_bytes(&meta("bc:2", "Course A", "2. More", "World"), &fake_mp3(), Source::Dub).unwrap();
    lib.add_mp3_bytes(&meta("bc:3", "Course B", "1. Other", "Thing"), &fake_mp3(), Source::Manual).unwrap();
    assert_eq!(lib.courses().unwrap(), vec!["Course A".to_string(), "Course B".to_string()]);

    let all = d.path().join("all.zip");
    assert_eq!(lib.export(&all, None, |_, _| {}).unwrap(), 3);
    let one = d.path().join("a.zip");
    assert_eq!(lib.export(&one, Some("Course A"), |_, _| {}).unwrap(), 2);

    let pc2 = Library::open(d.path().join("pc2")).unwrap();
    let r = pc2.import(&one, false, |_, _| {}).unwrap();
    assert_eq!(r.added.len(), 2);
    assert!(pc2.get("bc:1").unwrap().is_some() && pc2.get("bc:3").unwrap().is_none());
    // importing the full export adds the missing one and skips the identical two
    let r = pc2.import(&all, false, |_, _| {}).unwrap();
    assert_eq!((r.added.len(), r.skipped.len()), (1, 2));
    // and again: nothing changes, even with replace (same content)
    let r = pc2.import(&all, true, |_, _| {}).unwrap();
    assert_eq!(r.skipped.len(), 3);
    let (e, p) = pc2.get("bc:2").unwrap().unwrap();
    assert_eq!(e.source, Source::Import);
    assert_eq!(Library::media_id_in(&p).as_deref(), Some("bc:2"));
}

#[test]
fn tampered_import_is_rejected() {
    let d = tempfile::tempdir().unwrap();
    let lib = Library::open(d.path().join("pc1")).unwrap();
    lib.add_mp3_bytes(&meta("bc:1", "C", "M", "V"), &fake_mp3(), Source::Manual).unwrap();
    let z = d.path().join("x.zip");
    lib.export(&z, None, |_, _| {}).unwrap();
    let mut bytes = std::fs::read(&z).unwrap();
    let frame = [0xFFu8, 0xFB, 0x90, 0x64];
    let at = bytes.windows(4).rposition(|w| w == frame).unwrap();
    bytes[at + 10] ^= 0xFF;
    std::fs::write(&z, bytes).unwrap();
    let pc2 = Library::open(d.path().join("pc2")).unwrap();
    assert!(pc2.import(&z, false, |_, _| {}).is_err());
    assert!(pc2.list().unwrap().is_empty());
}

#[test]
fn remove_deletes_file_and_entry() {
    let d = tempfile::tempdir().unwrap();
    let lib = Library::open(d.path()).unwrap();
    lib.add_mp3_bytes(&meta("bc:1", "C", "M", "V"), &fake_mp3(), Source::Manual).unwrap();
    assert!(lib.remove("bc:1").unwrap());
    assert!(lib.get("bc:1").unwrap().is_none());
    assert!(!d.path().join("C").exists());
}

/// Runs only where ffmpeg is installed (PATH or FFMPEG_DIR).
#[test]
fn dub_wav_is_transcoded_with_ffmpeg() {
    let extra: Vec<_> = std::env::var_os("FFMPEG_DIR").map(std::path::PathBuf::from).into_iter().collect();
    let Some(ff) = ffmpeg::locate(&extra) else {
        eprintln!("ffmpeg not found; skipping transcode test");
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let wav = d.path().join("dub.wav");
    std::fs::write(&wav, sample::test_wav(3)).unwrap();
    let lib = Library::open(d.path().join("lib")).unwrap();
    let e = lib.add_with_ffmpeg(&ff, &meta("bc:9", "C", "M", "Dub"), &wav, Source::Dub).unwrap();
    let (_, p) = lib.get("bc:9").unwrap().unwrap();
    let head = std::fs::read(&p).unwrap();
    assert!(colombo_audio::library::looks_like_mp3(&head[..4]));
    assert!((e.duration_secs.unwrap() - 3.0).abs() < 0.2, "{:?}", e.duration_secs);
    assert_eq!(Library::media_id_in(&p).as_deref(), Some("bc:9"));
}

#[test]
fn relabel_moves_audio_saved_without_names() {
    let d = tempfile::tempdir().unwrap();
    let lib = Library::open(d.path()).unwrap();
    let bare = VideoMeta { media_id: "bc:7".into(), video: "Oracle Agentic AI Foundations".into(), ..Default::default() };
    let e = lib.add_mp3_bytes(&bare, &fake_mp3(), Source::Manual).unwrap();
    assert_eq!(e.file, "Sin curso/Oracle Agentic AI Foundations.mp3");
    let full = meta("bc:7", "Oracle Agentic AI Foundations", "1. Course Overview", "Course Introduction");
    let e = lib.relabel(&full).unwrap().expect("renamed");
    assert_eq!(e.file, "Oracle Agentic AI Foundations/Oracle Agentic AI Foundations - 1. Course Overview - Course Introduction.mp3");
    assert_eq!(e.source, Source::Manual);
    assert!(!d.path().join("Sin curso").exists(), "old folder cleaned up");
    assert!(lib.relabel(&full).unwrap().is_none(), "no-op when names match");
    let (_, p) = lib.get("bc:7").unwrap().unwrap();
    assert_eq!(Library::media_id_in(&p).as_deref(), Some("bc:7"));
}
