//! Extraction preflight for archive entries whose names collide on the destination (issue 5103).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use rf_archive::{extract, extract_asking_planned, CaseConflict, CollisionChoice, ExtractStats, Options, Place, Taken};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("rf-case-collision-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// Every file below `root`, relative (`/`-separated), with its bytes; directories are included.
fn tree(root: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
        if let Ok(read) = fs::read_dir(dir) {
            for e in read.flatten() {
                let p = e.path();
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                if p.is_dir() {
                    out.push((format!("{rel}/"), None));
                    walk(root, &p, out);
                } else {
                    out.push((rel, Some(fs::read(&p).unwrap())));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn files(root: &Path) -> Vec<(String, Vec<u8>)> {
    tree(root).into_iter().filter_map(|(p, b)| b.map(|b| (p, b))).collect()
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let mut zw = zip::ZipWriter::new(File::create(path).unwrap());
    let o = zip::write::SimpleFileOptions::default();
    for (name, data) in entries {
        if name.ends_with('/') {
            zw.add_directory(*name, o).unwrap();
        } else {
            zw.start_file(*name, o).unwrap();
            zw.write_all(data).unwrap();
        }
    }
    zw.finish().unwrap();
}

fn planned(
    zip: &Path,
    dest: &Path,
    choice: Option<CollisionChoice>,
) -> (anyhow::Result<(ExtractStats, PathBuf)>, Vec<CaseConflict>, usize) {
    let mut seen = Vec::new();
    let mut asked = 0usize;
    let mut resolve = |found: &[CaseConflict]| -> Option<CollisionChoice> {
        asked += 1;
        seen = found.to_vec();
        choice
    };
    let mut ask = |found: &[rf_archive::Clash]| Some(vec![Taken::KeepBoth; found.len()]);
    let res = extract_asking_planned(zip, dest, Place::Folder, &Options::default(), &mut ask, &mut resolve, &mut |_| {}, &|| false);
    (res, seen, asked)
}

#[test]
fn plain_extraction_still_keeps_both_entries_the_old_way() {
    let base = tmp("plain");
    let zip = base.join("case.zip");
    write_zip(&zip, &[("icons/appimage.ico", b"FIRST"), ("icons/Appimage.ico", b"SECOND")]);
    let out = base.join("out");
    let st = extract(&zip, &out, &mut |_| {}, &|| false).unwrap();
    assert_eq!((st.files, st.renamed, st.links_skipped), (2, 1, 0));
    let got = files(&out);
    assert_eq!(got.len(), 2, "{got:?}");
    let mut contents: Vec<Vec<u8>> = got.into_iter().map(|(_, b)| b).collect();
    contents.sort();
    assert_eq!(contents, [b"FIRST".to_vec(), b"SECOND".to_vec()], "no entry is lost");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn case_only_zip_entries_are_asked_about_before_anything_is_written() {
    for (choice, want, bytes) in [
        (CollisionChoice::KeepFirst, vec![("icons/appimage.ico".to_string(), b"FIRST".to_vec())], 5),
        (CollisionChoice::KeepLast, vec![("icons/Appimage.ico".to_string(), b"SECOND".to_vec())], 6),
    ] {
        let base = tmp("case-choice");
        let zip = base.join("case.zip");
        write_zip(&zip, &[("icons/appimage.ico", b"FIRST"), ("icons/Appimage.ico", b"SECOND")]);
        let out = base.join("out");
        let (res, seen, asked) = planned(&zip, &out, Some(choice));
        let (st, result) = res.unwrap();
        assert_eq!(result, out);
        assert_eq!(asked, 1, "asked once for the whole archive");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].entries.len(), 2);
        assert!(seen[0].entries.iter().any(|e| e.path == "icons/appimage.ico"));
        assert!(seen[0].entries.iter().any(|e| e.path == "icons/Appimage.ico"));
        assert_eq!(files(&out), want, "{choice:?}");
        assert_eq!((st.files, st.bytes, st.renamed), (1, bytes, 0), "{choice:?}");
        let _ = fs::remove_dir_all(&base);
    }
}

#[test]
fn keep_both_asks_then_extracts_both_under_their_own_names() {
    let base = tmp("both");
    let zip = base.join("case.zip");
    write_zip(&zip, &[("icons/appimage.ico", b"FIRST"), ("icons/Appimage.ico", b"SECOND")]);
    let out = base.join("out");
    let (res, seen, asked) = planned(&zip, &out, Some(CollisionChoice::KeepBoth));
    let (st, _) = res.unwrap();
    assert_eq!(asked, 1);
    assert_eq!(seen.len(), 1);
    assert_eq!((st.files, st.renamed), (2, 1));
    let got = files(&out);
    assert_eq!(got.len(), 2, "{got:?}");
    let mut contents: Vec<Vec<u8>> = got.iter().map(|(_, b)| b.clone()).collect();
    contents.sort();
    assert_eq!(contents, [b"FIRST".to_vec(), b"SECOND".to_vec()]);
    let names: Vec<&str> = got.iter().map(|(p, _)| p.as_str()).collect();
    assert!(names.iter().any(|p| *p == "icons/appimage.ico"), "{names:?}");
    assert!(names.iter().any(|p| *p == "icons/Appimage (2).ico" || *p == "icons/appimage (2).ico"), "{names:?}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn cancelling_the_name_question_writes_nothing() {
    let base = tmp("cancel");
    let zip = base.join("case.zip");
    write_zip(&zip, &[("icons/appimage.ico", b"FIRST"), ("icons/Appimage.ico", b"SECOND")]);
    let out = base.join("out");
    let (res, seen, asked) = planned(&zip, &out, None);
    let err = res.unwrap_err();
    assert!(err.downcast_ref::<rf_archive::Cancelled>().is_some(), "{err:#}");
    assert_eq!(asked, 1);
    assert_eq!(seen.len(), 1);
    assert!(!out.exists() || tree(&out).is_empty(), "{:?}", tree(&out));
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn file_against_folder_in_an_archive_keeps_the_chosen_side() {
    for (choice, want) in [
        (CollisionChoice::KeepFirst, vec![("icons/Appimage.ico".to_string(), b"FILE".to_vec())]),
        (CollisionChoice::KeepLast, vec![("icons/appimage.ico/x.txt".to_string(), b"CHILD".to_vec())]),
    ] {
        let base = tmp("file-folder");
        let zip = base.join("case.zip");
        write_zip(
            &zip,
            &[
                ("icons/Appimage.ico", b"FILE"),
                ("icons/appimage.ico/", b""),
                ("icons/appimage.ico/x.txt", b"CHILD"),
            ],
        );
        let out = base.join("out");
        let (res, seen, asked) = planned(&zip, &out, Some(choice));
        let (st, _) = res.unwrap();
        assert_eq!(asked, 1);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(files(&out), want, "{choice:?}");
        assert_eq!(st.files, 1, "{choice:?}");
        let _ = fs::remove_dir_all(&base);
    }
}

#[test]
fn implicit_folder_from_a_child_is_compared_with_a_file() {
    for (entries, choice, want) in [
        (
            vec![("foo", &b"OUTER"[..]), ("foo/bar.txt", &b"INNER"[..])],
            CollisionChoice::KeepFirst,
            vec![("foo".to_string(), b"OUTER".to_vec())],
        ),
        (
            vec![("foo/bar.txt", &b"INNER"[..]), ("foo", &b"OUTER"[..])],
            CollisionChoice::KeepFirst,
            vec![("foo/bar.txt".to_string(), b"INNER".to_vec())],
        ),
        (
            vec![("foo", &b"OUTER"[..]), ("foo/bar.txt", &b"INNER"[..])],
            CollisionChoice::KeepLast,
            vec![("foo/bar.txt".to_string(), b"INNER".to_vec())],
        ),
    ] {
        let base = tmp("implicit-folder");
        let zip = base.join("case.zip");
        write_zip(&zip, &entries);
        let out = base.join("out");
        let (res, seen, asked) = planned(&zip, &out, Some(choice));
        res.unwrap();
        assert_eq!(asked, 1, "{entries:?} {choice:?}");
        assert!(seen.iter().any(|c| c.name == "foo"), "{seen:?}");
        assert_eq!(files(&out), want, "{entries:?} {choice:?}");
        let _ = fs::remove_dir_all(&base);
    }
}

#[test]
fn unique_archive_does_not_ask_and_extracts_everything() {
    let base = tmp("unique");
    let zip = base.join("unique.zip");
    write_zip(&zip, &[("a.txt", b"A"), ("sub/B.txt", b"B"), ("Sub/c.txt", b"C")]);
    let out = base.join("out");
    let (res, seen, asked) = planned(&zip, &out, Some(CollisionChoice::KeepLast));
    let (st, _) = res.unwrap();
    assert_eq!((asked, seen.len(), st.files, st.renamed), (0, 0, 3, 0));
    let got = files(&out);
    assert_eq!(got.len(), 3, "{got:?}");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn link_entries_are_skipped_and_counted_for_the_warning() {
    let base = tmp("links");
    let zip = base.join("links.zip");
    {
        let mut zw = zip::ZipWriter::new(File::create(&zip).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        zw.add_symlink("link", "target.txt", o).unwrap();
        zw.start_file("target.txt", o).unwrap();
        zw.write_all(b"DATA").unwrap();
        zw.finish().unwrap();
    }
    let listed = rf_archive::list(&zip).unwrap();
    let link = listed.iter().find(|e| e.path == "link").expect("link listed");
    assert!(link.is_link, "the listing identifies the link entry: {listed:?}");

    let out = base.join("out");
    let (res, seen, asked) = planned(&zip, &out, Some(CollisionChoice::KeepFirst));
    let (st, _) = res.unwrap();
    assert_eq!((asked, seen.len()), (0, 0));
    assert_eq!((st.files, st.skipped, st.links_skipped), (1, 1, 1));
    assert_eq!(files(&out), [("target.txt".to_string(), b"DATA".to_vec())]);
    assert!(!out.join("link").exists(), "a link is not written as a regular file");
    let _ = fs::remove_dir_all(&base);
}
