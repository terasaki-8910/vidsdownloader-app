//! Library add/search/update behavior: Japanese and ASCII text search, site and
//! date filters, LIKE wildcard escaping, missing-item handling, and ordering.

use vids_core::store::{LibraryQuery, NewLibraryItem, SavedHistoryItem, Store};

fn sample_item(path: &str) -> NewLibraryItem {
    NewLibraryItem {
        job_id: None,
        site: None,
        video_id: None,
        url: None,
        title: None,
        uploader: None,
        published_at: None,
        duration_s: None,
        path: path.to_owned(),
        comments_path: None,
        size_bytes: None,
    }
}

fn base_query() -> LibraryQuery {
    LibraryQuery {
        text: None,
        site: None,
        published_from: None,
        published_to: None,
        include_missing: false,
        limit: 50,
        offset: 0,
    }
}

#[test]
fn search_matches_japanese_substring_in_title() {
    let store = Store::open_in_memory().unwrap();
    let mut a = sample_item("/lib/a.mp4");
    a.title = Some("新・豪血寺一族 -煩悩解放- レッツゴー！陰陽師".to_owned());
    store.add_library_item(a, 1).unwrap();
    let mut b = sample_item("/lib/b.mp4");
    b.title = Some("別の動画".to_owned());
    store.add_library_item(b, 2).unwrap();

    let mut query = base_query();
    query.text = Some("陰陽師".to_owned());
    let results = store.search_library(&query).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].path, "/lib/a.mp4");
}

#[test]
fn search_text_is_ascii_case_insensitive() {
    let store = Store::open_in_memory().unwrap();
    let mut item = sample_item("/lib/rust.mp4");
    item.title = Some("Rust Tutorial".to_owned());
    let id = store.add_library_item(item, 1).unwrap();

    let mut query = base_query();
    query.text = Some("RUST".to_owned());
    assert_eq!(ids_of(&store, &query), vec![id]);

    query.text = Some("rust".to_owned());
    assert_eq!(ids_of(&store, &query), vec![id]);

    query.text = Some("tutorial".to_owned());
    assert_eq!(ids_of(&store, &query), vec![id]);
}

#[test]
fn search_text_matches_uploader_too() {
    let store = Store::open_in_memory().unwrap();
    let mut item = sample_item("/lib/u.mp4");
    item.title = Some("Untitled".to_owned());
    item.uploader = Some("Example Channel".to_owned());
    let id = store.add_library_item(item, 1).unwrap();

    let mut query = base_query();
    query.text = Some("channel".to_owned());
    assert_eq!(ids_of(&store, &query), vec![id]);
}

#[test]
fn search_escapes_like_wildcards_in_text() {
    let store = Store::open_in_memory().unwrap();
    let mut underscore_literal = sample_item("/lib/underscore_literal.mp4");
    underscore_literal.title = Some("xx a_b yy".to_owned());
    let id_underscore = store.add_library_item(underscore_literal, 1).unwrap();

    let mut underscore_wildcard = sample_item("/lib/underscore_wildcard.mp4");
    underscore_wildcard.title = Some("xx aXb yy".to_owned());
    store.add_library_item(underscore_wildcard, 2).unwrap();

    let mut percent_literal = sample_item("/lib/percent_literal.mp4");
    percent_literal.title = Some("xx c%d yy".to_owned());
    let id_percent = store.add_library_item(percent_literal, 3).unwrap();

    let mut percent_wildcard = sample_item("/lib/percent_wildcard.mp4");
    percent_wildcard.title = Some("xx cXXXd yy".to_owned());
    store.add_library_item(percent_wildcard, 4).unwrap();

    let mut query = base_query();
    query.text = Some("a_b".to_owned());
    assert_eq!(ids_of(&store, &query), vec![id_underscore]);

    query.text = Some("c%d".to_owned());
    assert_eq!(ids_of(&store, &query), vec![id_percent]);
}

#[test]
fn search_filters_by_site_and_inclusive_date_range() {
    let store = Store::open_in_memory().unwrap();
    let mut a = sample_item("/lib/a.mp4");
    a.site = Some("youtube".to_owned());
    a.published_at = Some(1_000);
    let id_a = store.add_library_item(a, 1).unwrap();

    let mut b = sample_item("/lib/b.mp4");
    b.site = Some("youtube".to_owned());
    b.published_at = Some(2_000);
    let id_b = store.add_library_item(b, 2).unwrap();

    let mut c = sample_item("/lib/c.mp4");
    c.site = Some("niconico".to_owned());
    c.published_at = Some(1_500);
    store.add_library_item(c, 3).unwrap();

    let mut query = base_query();
    query.site = Some("youtube".to_owned());
    query.published_from = Some(1_000);
    query.published_to = Some(1_000);
    assert_eq!(ids_of(&store, &query), vec![id_a]);

    let mut query = base_query();
    query.site = Some("youtube".to_owned());
    query.published_from = Some(1_000);
    query.published_to = Some(2_000);
    let mut ids = ids_of(&store, &query);
    ids.sort_unstable();
    let mut expected = vec![id_a, id_b];
    expected.sort_unstable();
    assert_eq!(ids, expected);
}

#[test]
fn search_excludes_missing_unless_asked() {
    let store = Store::open_in_memory().unwrap();
    let id_present = store
        .add_library_item(sample_item("/lib/present.mp4"), 1)
        .unwrap();
    let id_missing = store
        .add_library_item(sample_item("/lib/missing.mp4"), 2)
        .unwrap();
    store.set_missing(id_missing, true).unwrap();

    let mut query = base_query();
    assert_eq!(ids_of(&store, &query), vec![id_present]);

    query.include_missing = true;
    let mut ids = ids_of(&store, &query);
    ids.sort_unstable();
    let mut expected = vec![id_present, id_missing];
    expected.sort_unstable();
    assert_eq!(ids, expected);
}

#[test]
fn search_orders_by_added_at_desc_then_id_desc() {
    let store = Store::open_in_memory().unwrap();
    let id1 = store
        .add_library_item(sample_item("/lib/1.mp4"), 1_000)
        .unwrap();
    let id2 = store
        .add_library_item(sample_item("/lib/2.mp4"), 1_000)
        .unwrap();
    let id3 = store
        .add_library_item(sample_item("/lib/3.mp4"), 2_000)
        .unwrap();

    let ids = ids_of(&store, &base_query());
    assert_eq!(ids, vec![id3, id2, id1]);
}

#[test]
fn search_respects_limit_and_offset() {
    let store = Store::open_in_memory().unwrap();
    let ids: Vec<i64> = (0..5i64)
        .map(|index| {
            store
                .add_library_item(sample_item(&format!("/lib/{index}.mp4")), 1_000 + index)
                .unwrap()
        })
        .collect();

    let mut query = base_query();
    query.limit = 2;
    assert_eq!(ids_of(&store, &query), vec![ids[4], ids[3]]);

    query.offset = 2;
    assert_eq!(ids_of(&store, &query), vec![ids[2], ids[1]]);
}

#[test]
fn set_comments_path_sets_and_clears() {
    let store = Store::open_in_memory().unwrap();
    let id = store
        .add_library_item(sample_item("/lib/a.mp4"), 1)
        .unwrap();

    store.set_comments_path(id, Some("/lib/a.ass")).unwrap();
    assert_eq!(
        store.get_library_item(id).unwrap().comments_path,
        Some("/lib/a.ass".to_owned())
    );

    store.set_comments_path(id, None).unwrap();
    assert_eq!(store.get_library_item(id).unwrap().comments_path, None);
}

#[test]
fn delete_library_item_removes_the_row() {
    let store = Store::open_in_memory().unwrap();
    let id = store
        .add_library_item(sample_item("/lib/a.mp4"), 1)
        .unwrap();
    store.delete_library_item(id).unwrap();
    assert!(store.get_library_item(id).is_err());
    assert!(store.delete_library_item(id).is_ok());
}

fn video_item(path: &str, site: &str, video_id: &str) -> NewLibraryItem {
    let mut item = sample_item(path);
    item.site = Some(site.to_owned());
    item.video_id = Some(video_id.to_owned());
    item
}

#[test]
fn latest_library_item_returns_the_newest_row_for_the_pair() {
    let store = Store::open_in_memory().unwrap();
    store
        .add_library_item(video_item("/lib/old.mp4", "Youtube", "abc123"), 1_000)
        .unwrap();
    let newest = store
        .add_library_item(video_item("/lib/new.mp4", "Youtube", "abc123"), 2_000)
        .unwrap();
    store
        .add_library_item(video_item("/lib/other-id.mp4", "Youtube", "zzz999"), 3_000)
        .unwrap();
    store
        .add_library_item(
            video_item("/lib/other-site.mp4", "Niconico", "abc123"),
            4_000,
        )
        .unwrap();

    let item = store
        .latest_library_item("Youtube", "abc123")
        .unwrap()
        .expect("the pair is in the library");
    assert_eq!(item.id, newest);
    assert_eq!(item.path, "/lib/new.mp4");
    assert_eq!(item.added_at, 2_000);
    assert_eq!(store.latest_library_item("Youtube", "nope").unwrap(), None);
    assert_eq!(store.latest_library_item("Twitch", "abc123").unwrap(), None);
}

#[test]
fn latest_library_item_breaks_a_tie_by_id_and_keeps_missing_rows() {
    let store = Store::open_in_memory().unwrap();
    store
        .add_library_item(video_item("/lib/1.mp4", "Youtube", "abc123"), 1_000)
        .unwrap();
    let second = store
        .add_library_item(video_item("/lib/2.mp4", "Youtube", "abc123"), 1_000)
        .unwrap();
    assert_eq!(
        store
            .latest_library_item("Youtube", "abc123")
            .unwrap()
            .unwrap()
            .id,
        second
    );

    store.set_missing(second, true).unwrap();
    let item = store
        .latest_library_item("Youtube", "abc123")
        .unwrap()
        .expect("a missing row is still returned");
    assert_eq!(item.id, second);
    assert!(item.missing);
}

#[test]
fn get_library_item_on_missing_id_errors() {
    let store = Store::open_in_memory().unwrap();
    assert!(store.get_library_item(999).is_err());
}

#[test]
fn add_library_item_rejects_duplicate_path() {
    let store = Store::open_in_memory().unwrap();
    store
        .add_library_item(sample_item("/lib/a.mp4"), 1)
        .unwrap();
    assert!(
        store
            .add_library_item(sample_item("/lib/a.mp4"), 2)
            .is_err()
    );
}

fn history_rows(path: &std::path::Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM saved_history", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn adding_a_video_records_it_as_the_newest_save_in_the_saved_history() {
    let store = Store::open_in_memory().unwrap();
    // Library ids run ahead of the history's own row ids, so a wrong id would show.
    for index in 0..3 {
        store
            .add_library_item(sample_item(&format!("/lib/other{index}.mp4")), 1)
            .unwrap();
    }
    assert_eq!(store.saved_history_item("Youtube", "abc123").unwrap(), None);

    let mut first = video_item("/lib/first.mp4", "Youtube", "abc123");
    first.url = Some("https://example.com/first".to_owned());
    let id = store.add_library_item(first, 1_000).unwrap();
    assert_eq!(id, 4);
    assert_eq!(store.get_library_item(id).unwrap().path, "/lib/first.mp4");
    assert_eq!(
        store.saved_history_item("Youtube", "abc123").unwrap(),
        Some(SavedHistoryItem {
            url: Some("https://example.com/first".to_owned()),
            path: "/lib/first.mp4".to_owned(),
            saved_at: 1_000,
        })
    );

    // Saved again: the url, path and time are the new save's, with no second entry.
    let mut again = video_item("/lib/again.mp4", "Youtube", "abc123");
    again.url = Some("https://example.com/again".to_owned());
    store.add_library_item(again, 2_000).unwrap();
    let entry = store
        .saved_history_item("Youtube", "abc123")
        .unwrap()
        .unwrap();
    assert_eq!(entry.url.as_deref(), Some("https://example.com/again"));
    assert_eq!(entry.path, "/lib/again.mp4");
    assert_eq!(entry.saved_at, 2_000);

    // A save without a url takes the new (empty) url too.
    store
        .add_library_item(video_item("/lib/third.mp4", "Youtube", "abc123"), 3_000)
        .unwrap();
    let entry = store
        .saved_history_item("Youtube", "abc123")
        .unwrap()
        .unwrap();
    assert_eq!(entry.url, None);
    assert_eq!(entry.path, "/lib/third.mp4");

    // Another site, or another id, is another video.
    store
        .add_library_item(video_item("/lib/nico.mp4", "Niconico", "abc123"), 4_000)
        .unwrap();
    assert_eq!(
        store
            .saved_history_item("Niconico", "abc123")
            .unwrap()
            .unwrap()
            .path,
        "/lib/nico.mp4"
    );
    assert_eq!(
        store
            .saved_history_item("Youtube", "abc123")
            .unwrap()
            .unwrap()
            .path,
        "/lib/third.mp4"
    );
    assert_eq!(store.saved_history_item("Youtube", "other").unwrap(), None);
}

#[test]
fn an_item_without_a_site_or_a_usable_video_id_is_not_recorded_in_the_saved_history() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("library.db");
    let store = Store::open(&db).unwrap();
    let mut no_site = sample_item("/lib/no-site.mp4");
    no_site.video_id = Some("orphan".to_owned());
    let mut no_id = sample_item("/lib/no-id.mp4");
    no_id.site = Some("Youtube".to_owned());
    store
        .add_library_item(sample_item("/lib/bare.mp4"), 1)
        .unwrap();
    store.add_library_item(no_site, 2).unwrap();
    store.add_library_item(no_id, 3).unwrap();
    store
        .add_library_item(video_item("/lib/empty-id.mp4", "Youtube", ""), 4)
        .unwrap();

    assert_eq!(history_rows(&db), 0);
    assert_eq!(store.saved_history_item("Youtube", "").unwrap(), None);
}

#[test]
fn a_failed_history_write_leaves_no_library_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("library.db");
    let store = Store::open(&db).unwrap();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_history BEFORE INSERT ON saved_history
             BEGIN SELECT RAISE(ABORT, 'history refused'); END;",
        )
        .unwrap();

    assert!(
        store
            .add_library_item(video_item("/lib/a.mp4", "Youtube", "abc123"), 1)
            .is_err()
    );
    assert!(
        store.search_library(&all_rows()).unwrap().is_empty(),
        "the library row went with the failed history write"
    );
}

fn all_rows() -> LibraryQuery {
    LibraryQuery {
        include_missing: true,
        ..base_query()
    }
}

#[test]
fn has_saved_record_counts_a_library_row_or_a_history_entry() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("library.db");
    let store = Store::open(&db).unwrap();
    assert!(!store.has_saved_record("Youtube", "abc123").unwrap());

    let id = store
        .add_library_item(video_item("/lib/a.mp4", "Youtube", "abc123"), 1)
        .unwrap();
    assert!(store.has_saved_record("Youtube", "abc123").unwrap());
    assert!(!store.has_saved_record("Niconico", "abc123").unwrap());
    assert!(!store.has_saved_record("Youtube", "other").unwrap());

    // A library row marked missing is still a saved video.
    store.set_missing(id, true).unwrap();
    assert!(store.has_saved_record("Youtube", "abc123").unwrap());

    // Only the library row: a database whose history lacks the entry.
    let raw = rusqlite::Connection::open(&db).unwrap();
    raw.execute("DELETE FROM saved_history", []).unwrap();
    assert!(store.has_saved_record("Youtube", "abc123").unwrap());

    // Only the history entry.
    store
        .add_library_item(video_item("/lib/b.mp4", "Youtube", "kept"), 2)
        .unwrap();
    raw.execute("DELETE FROM library_items", []).unwrap();
    assert!(store.has_saved_record("Youtube", "kept").unwrap());
    assert!(!store.has_saved_record("Youtube", "abc123").unwrap());
}

fn ids_of(store: &Store, query: &LibraryQuery) -> Vec<i64> {
    store
        .search_library(query)
        .unwrap()
        .iter()
        .map(|item| item.id)
        .collect()
}
