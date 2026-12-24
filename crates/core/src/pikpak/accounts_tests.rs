//! Which account serves a file, with a stand-in drive for each account.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::api_tests::item;
use super::copies_tests::FakeDrive;
use super::*;
use crate::queue::CancelToken;

const SIZE: u64 = 4 * 1024 * 1024;

fn drives() -> [FakeDrive; 2] {
    ["https://first.example", "https://second.example"]
        .map(|base| FakeDrive::new(9 * SIZE, 100 * SIZE, SIZE, base))
}

fn file(name: &str) -> PikPakItem {
    PikPakItem {
        file_id: name.to_owned(),
        size: SIZE,
        ..item()
    }
}

fn ask(accounts: &Accounts, item: &PikPakItem) -> Result<Grant, PikPakError> {
    accounts.link(item, &CancelToken::new())
}

/// The name of the account that serves the file.
fn served_by(accounts: &Accounts, name: &str) -> String {
    let grant = ask(accounts, &file(name)).unwrap();
    let account = grant.account.clone().unwrap();
    assert!(grant.link.url.contains(&format!("{account}.example")));
    account
}

fn set_allowance(drive: &FakeDrive, allowance: u64) {
    drive.state.lock().unwrap().allowance = allowance;
}

fn at_the_limit(result: &Result<Grant, PikPakError>) -> bool {
    matches!(result, Err(PikPakError::DailyLimit(_)))
}

fn current(accounts: &Accounts) -> Option<i64> {
    let states = accounts.states();
    let mut current = states.iter().filter(|state| state.current);
    let id = current.next().map(|state| state.id);
    assert!(current.next().is_none());
    id
}

/// Until answers about the allowance and refusals are no longer used.
fn a_while() {
    std::thread::sleep(Duration::from_millis(70));
}

#[test]
fn the_next_account_takes_over_at_the_limit_and_the_first_copy_is_removed() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    assert_eq!(current(&accounts), Some(1));
    assert_eq!(served_by(&accounts, "one"), "first");
    drives[0].state.lock().unwrap().spend();
    a_while();
    // The file goes on in the drive of the other account.
    assert_eq!(served_by(&accounts, "one"), "second");
    assert_eq!(current(&accounts), Some(2));
    // Later files stay there, also when the first account could serve them again.
    set_allowance(&drives[0], 100 * SIZE);
    a_while();
    assert_eq!(served_by(&accounts, "two"), "second");
    assert_eq!(drives.each_ref().map(FakeDrive::copies), [1, 2]);

    accounts.let_go(&file("two"), OwnCopies::Delete).unwrap();
    assert_eq!(drives.each_ref().map(FakeDrive::left_over), [0, 1]);
}

#[test]
fn the_next_account_waits_for_the_downloads_of_the_one_before() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    let running = ask(&accounts, &file("one")).unwrap();
    set_allowance(&drives[0], 0);
    a_while();
    for _ in 0..2 {
        let result = ask(&accounts, &file("two"));
        assert_eq!(result.err(), Some(PikPakError::AccountInUse));
    }
    assert_eq!((current(&accounts), drives[1].copies()), (Some(1), 0));
    drop(running);
    assert_eq!(served_by(&accounts, "two"), "second");
}

#[test]
fn a_file_that_finds_an_account_in_use_says_what_it_waits_for() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    let full = |drive: &FakeDrive| drive.state.lock().unwrap().occupy(9 * SIZE);
    let ask_in_vain = || {
        assert_eq!(
            ask(&accounts, &file("one")).err(),
            Some(PikPakError::DriveFull)
        )
    };
    assert_eq!(accounts.in_use(&file("two")), PikPakError::AccountInUse);
    // No drive has room, and no account is at its limit.
    drives.iter().for_each(full);
    ask_in_vain();
    assert_eq!(accounts.in_use(&file("two")), PikPakError::DriveFull);
    // One is: that is what ends first, or the download that runs.
    drives[1].state.lock().unwrap().empty();
    set_allowance(&drives[1], 0);
    a_while();
    ask_in_vain();
    assert_eq!(accounts.in_use(&file("two")), PikPakError::AccountInUse);
}

#[test]
fn a_file_that_only_asks_another_account_is_waited_for() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    let cancel = CancelToken::new();
    let asking = accounts.claim(2, &file("one"), &cancel).unwrap();
    std::thread::scope(|scope| {
        let two = scope.spawn(|| served_by(&accounts, "two"));
        let three = scope.spawn(|| accounts.claim(1, &file("three"), &cancel).err());
        std::thread::sleep(Duration::from_millis(120));
        assert!(!three.is_finished());
        cancel.cancel();
        assert_eq!(three.join().unwrap(), Some(PikPakError::Canceled));
        drop(asking);
        two.join().unwrap();
    });
}

#[test]
fn an_account_with_too_little_left_gets_no_useless_copy() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    set_allowance(&drives[0], SIZE - 1);
    assert_eq!(served_by(&accounts, "one"), "second");
    assert_eq!(drives[0].copies(), 0);
    // With no better one it is asked all the same: PikPak has the last word.
    set_allowance(&drives[1], SIZE - 2);
    a_while();
    assert!(at_the_limit(&ask(&accounts, &file("two"))));
    a_while();
    assert!(at_the_limit(&ask(&accounts, &file("three"))));
    // One waiting copy in each drive says when the limit is over.
    assert_eq!(drives.each_ref().map(FakeDrive::copies), [1, 2]);

    // The next day each file is served, and the waiting copy is used.
    for drive in &drives {
        set_allowance(drive, 100 * SIZE);
    }
    a_while();
    for name in ["two", "three"] {
        assert_eq!(served_by(&accounts, name), "second");
    }
    assert_eq!(drives[1].copies(), 3);
}

#[test]
fn an_account_at_its_limit_is_not_asked_by_every_file_of_a_queue() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    for drive in &drives {
        set_allowance(drive, 0);
    }
    assert!(at_the_limit(&ask(&accounts, &file("one"))));
    let requests = || drives.each_ref().map(|drive| drive.requests());
    let before = requests();
    for n in 0..20 {
        assert!(at_the_limit(&ask(&accounts, &file(&format!("file{n}")))));
    }
    assert_eq!(requests(), before);
}

#[test]
fn an_account_without_a_login_is_passed_over() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    accounts.sign_out(1);
    // Nobody to choose from, so the name says nothing.
    let grant = ask(&accounts, &file("one")).unwrap();
    assert!(grant.link.url.starts_with("https://second.example"));
    assert_eq!(
        (grant.account.as_deref(), current(&accounts)),
        (None, Some(2))
    );
    drop(grant);
    accounts.sign_out(2);
    let result = ask(&accounts, &file("one"));
    assert!(matches!(
        result.err(),
        Some(PikPakError::LoginRequired { .. })
    ));
    assert_eq!(current(&accounts), None);
}

#[test]
fn each_account_is_another_pikpak_user() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    let mut offers = accounts.offers().unwrap();
    accounts.sign_out(2);
    drives[1].state.lock().unwrap().user = "user1".to_owned();
    assert_eq!(accounts.sign_in(2, "token"), Err(PikPakError::KnownAccount));
    // The newer login of that user is kept, but with the account that had it.
    assert!(accounts.states()[0].signed_in && !accounts.states()[1].signed_in);
    ask(&accounts, &file("one")).unwrap();
    assert_eq!(drives[0].last_login(), "Bearer access-1");
    assert!(!offers.has_changed().unwrap());

    drives[1].state.lock().unwrap().user = "user3".to_owned();
    accounts.sign_in(2, "token").unwrap();
    assert!(offers.has_changed().unwrap());
    offers.mark_unchanged();
    // Logging in again to the same one is fine.
    accounts.sign_in(2, "token").unwrap();
    assert!(accounts.states()[1].signed_in);
}

#[test]
fn a_new_order_a_new_name_and_a_removed_account_count_at_once() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    assert_eq!(served_by(&accounts, "one"), "first");
    let named = |list: &[(i64, &str)]| {
        let list = list.iter().map(|(id, name)| (*id, (*name).to_owned()));
        accounts.set(list.collect(), |_| unreachable!());
    };
    named(&[(1, "still"), (2, "second")]);
    assert_eq!(
        ask(&accounts, &file("two")).unwrap().account.unwrap(),
        "still"
    );
    named(&[(2, "second"), (1, "still")]);
    assert_eq!(current(&accounts), Some(2));
    assert_eq!(served_by(&accounts, "three"), "second");
    named(&[(1, "still")]);
    let grant = ask(&accounts, &file("four")).unwrap();
    assert!(grant.link.url.starts_with("https://first.example"));
}

#[test]
fn a_switch_is_announced_once() {
    let drives = drives();
    let copies = Copies::new(Arc::<api_tests::MemoryCopies>::default());
    let switches = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&switches);
    let accounts = Accounts::new(
        Arc::new(drives[0].open(&Arc::default(), &copies)),
        Arc::clone(&copies),
        move || {
            count.fetch_add(1, Ordering::SeqCst);
        },
    );
    accounts.set(vec![(1, "a".to_owned()), (2, "b".to_owned())], |id| {
        let user = copies_tests::login(&format!("user{id}"));
        drives[usize::try_from(id).unwrap() - 1].open(&user, &copies)
    });
    ask(&accounts, &file("one")).unwrap();
    ask(&accounts, &file("two")).unwrap();
    assert_eq!(switches.load(Ordering::SeqCst), 1);
    set_allowance(&drives[0], 0);
    a_while();
    ask(&accounts, &file("three")).unwrap();
    assert_eq!(switches.load(Ordering::SeqCst), 2);
}

#[test]
fn the_quota_names_the_limit_that_is_reached_first() {
    let drives = drives();
    let accounts = FakeDrive::accounts([&drives[0], &drives[1]]);
    ask(&accounts, &file("one")).unwrap();
    let client = accounts.client(1).unwrap();
    assert_eq!(
        client.quota().unwrap(),
        Quota {
            download_left: Some(99 * SIZE),
            download_limit: Some(1 << 40),
            daily: true,
            drive_used: Some(SIZE),
            drive_limit: Some(9 * SIZE),
        }
    );
    set_allowance(&drives[0], 5_000_000_000);
    let quota = client.quota().unwrap();
    assert_eq!(
        (quota.download_left, quota.download_limit, quota.daily),
        (Some(3_999_999_995), Some(4_000_000_000), false)
    );
}
