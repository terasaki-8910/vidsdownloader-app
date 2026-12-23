//! Several PikPak logins behind one source of links.
//!
//! One account is used at a time. When it has reached its limit, the next one in the user's
//! order takes over, but not before every download from the one before has ended.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::watch;

use super::api::lock;
use super::copies::Copies;
use super::job::{Grant, LinkSource, limit_day};
use super::{OwnCopies, PikPakClient, PikPakError, PikPakItem};
use crate::cookie_jar::unix_now;
use crate::queue::CancelToken;

/// How long, in ticks, an account that refused a file for its limit is not asked for one of
/// that size again. The files of a queue all ask at the same time.
const SPENT_TICKS: u32 = 60;

/// An account as the settings show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountState {
    pub id: i64,
    pub signed_in: bool,
    /// Downloads use this one.
    pub current: bool,
}

/// The user's PikPak accounts in the order they are used.
pub struct Accounts {
    /// Used while no account is logged in.
    guest: Arc<PikPakClient>,
    copies: Arc<Copies>,
    state: Arc<Mutex<State>>,
    /// Sent when a file that waits for the limit may find an account to go on with.
    offers: watch::Sender<()>,
    /// Called when another account is used from now on.
    switched: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct State {
    list: Vec<Account>,
    /// The account that gave the last link.
    current: Option<i64>,
    /// Links in use, by account. Holds an account that was removed for as long as a download
    /// uses it.
    claims: HashMap<i64, usize>,
}

#[derive(Clone)]
struct Account {
    id: i64,
    label: String,
    client: Arc<PikPakClient>,
    spent: Option<Spent>,
}

/// An account's limit was too low for a file of `size` bytes.
#[derive(Clone, Copy)]
struct Spent {
    size: u64,
    at: Instant,
    day: i64,
}

/// Counts a link among those in use of its account.
pub(super) struct Claim {
    state: Arc<Mutex<State>>,
    id: i64,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        if let Some(count) = state.claims.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                state.claims.remove(&self.id);
            }
        }
    }
}

impl Account {
    fn is_spent(&self, size: u64) -> bool {
        self.spent.is_some_and(|spent| {
            size >= spent.size
                && spent.day == limit_day(unix_now())
                && spent.at.elapsed() < self.client.tick * SPENT_TICKS
        })
    }
}

impl State {
    /// The account in use: the one downloads run from, else the last one, else the first.
    fn using(&self) -> Option<i64> {
        let signed_in = |id: &i64| {
            self.list
                .iter()
                .any(|account| account.id == *id && account.client.signed_in())
        };
        self.claims
            .keys()
            .copied()
            .find(signed_in)
            .or(self.current.filter(signed_in))
            .or_else(|| {
                self.list
                    .iter()
                    .find(|account| account.client.signed_in())
                    .map(|account| account.id)
            })
    }

    fn find(&mut self, id: i64) -> Option<&mut Account> {
        self.list.iter_mut().find(|account| account.id == id)
    }
}

impl Accounts {
    /// `guest` has no login and shares `copies` with the client of every account.
    pub fn new(
        guest: Arc<PikPakClient>,
        copies: Arc<Copies>,
        switched: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            guest,
            copies,
            state: Arc::default(),
            offers: watch::Sender::new(()),
            switched: Box::new(switched),
        }
    }

    /// Takes over the accounts, by id and name, in the order of use. `open` makes the client
    /// of one that is new. A new order counts from the next free moment on.
    pub fn set(&self, accounts: Vec<(i64, String)>, open: impl Fn(i64) -> PikPakClient) {
        let mut state = lock(&self.state);
        let mut old = std::mem::take(&mut state.list);
        let order: Vec<i64> = old.iter().map(|account| account.id).collect();
        for (id, label) in accounts {
            let known = old.iter().position(|account| account.id == id);
            let account = match known {
                Some(at) => Account {
                    label,
                    ..old.swap_remove(at)
                },
                None => Account {
                    id,
                    label,
                    client: Arc::new(open(id)),
                    spent: None,
                },
            };
            state.list.push(account);
        }
        let kept = state
            .list
            .iter()
            .map(|account| account.id)
            .filter(|id| order.contains(id));
        let places: Vec<_> = kept
            .map(|id| order.iter().position(|old| *old == id))
            .collect();
        if !places.is_sorted() {
            state.current = None;
        }
    }

    pub fn states(&self) -> Vec<AccountState> {
        let state = lock(&self.state);
        let using = state.using();
        state
            .list
            .iter()
            .map(|account| AccountState {
                id: account.id,
                signed_in: account.client.signed_in(),
                current: using == Some(account.id),
            })
            .collect()
    }

    pub fn client(&self, id: i64) -> Option<Arc<PikPakClient>> {
        lock(&self.state)
            .find(id)
            .map(|account| Arc::clone(&account.client))
    }

    /// The client of the account in use, for reading a share.
    pub fn current(&self) -> Arc<PikPakClient> {
        let mut state = lock(&self.state);
        let using = state.using();
        using
            .and_then(|id| state.find(id))
            .map_or(&self.guest, |account| &account.client)
            .clone()
    }

    /// Logs in to one account. Each account of the list has to be another PikPak user.
    pub fn sign_in(&self, id: i64, refresh_token: &str) -> Result<(), PikPakError> {
        let (client, others) = {
            let state = lock(&self.state);
            let (own, others): (Vec<_>, Vec<_>) = state
                .list
                .iter()
                .cloned()
                .partition(|account| account.id == id);
            let Some(own) = own.into_iter().next() else {
                return Err(PikPakError::LoginRequired {
                    preview_bytes: None,
                });
            };
            (own.client, others)
        };
        let session = client.trade(refresh_token)?;
        let known = others.iter().find(|other| {
            !session.user_id.is_empty()
                && other.client.signed_in()
                && other.client.user_id() == session.user_id
        });
        if let Some(known) = known {
            // PikPak may have ended the older login of the same user.
            known.client.sign_in(session);
            return Err(PikPakError::KnownAccount);
        }
        client.sign_in(session);
        if let Some(account) = lock(&self.state).find(id) {
            account.spent = None;
        }
        self.offers.send_replace(());
        Ok(())
    }

    pub fn sign_out(&self, id: i64) {
        if let Some(client) = self.client(id) {
            client.sign_out();
        }
    }

    /// See [`Copies::keep_needed`].
    pub fn keep_needed(&self, needed: impl FnOnce() -> Option<Vec<(String, String)>>) {
        self.copies.keep_needed(needed);
    }

    /// Removes the copies no download needs from the drives of all accounts and returns how
    /// many are gone. Trouble with one account does not keep the others full.
    pub fn remove_copies(&self, how: OwnCopies) -> Result<usize, PikPakError> {
        if how == OwnCopies::Keep {
            self.copies.leave_there();
            return Ok(0);
        }
        let mut removed = 0;
        let mut failed = None;
        for account in self.signed_in() {
            match account.client.remove_copies(how) {
                Ok(count) => removed += count,
                Err(error) => {
                    failed.get_or_insert(error);
                }
            }
        }
        failed.map_or(Ok(removed), Err)
    }

    /// The accounts with a login, in the user's order.
    fn signed_in(&self) -> Vec<Account> {
        lock(&self.state)
            .list
            .iter()
            .filter(|account| account.client.signed_in())
            .cloned()
            .collect()
    }

    /// The accounts to ask for a link of the item: the one in use, then those with a copy of
    /// it, then the others in the user's order.
    fn candidates(&self, item: &PikPakItem) -> Vec<Account> {
        let mut accounts = self.signed_in();
        // A copy only the item knows of was made when there was one account.
        if let Some(first) = accounts.first() {
            first.client.remember_copy(item);
        }
        let using = {
            let state = lock(&self.state);
            let chosen = state.current.is_some() || !state.claims.is_empty();
            chosen.then(|| state.using()).flatten()
        };
        accounts.sort_by_key(|account| {
            Reverse((using == Some(account.id), account.client.has_copy(item)))
        });
        accounts
    }

    /// Takes the account for a link, unless downloads still run from another one.
    fn claim(&self, id: i64) -> Result<Claim, PikPakError> {
        let mut state = lock(&self.state);
        if state.claims.keys().any(|other| *other != id) {
            return Err(PikPakError::AccountInUse);
        }
        *state.claims.entry(id).or_default() += 1;
        Ok(Claim {
            state: Arc::clone(&self.state),
            id,
        })
    }

    fn is_spent(&self, account: &Account, item: &PikPakItem) -> bool {
        let spent = lock(&self.state)
            .find(account.id)
            .is_some_and(|account| account.is_spent(item.size));
        spent && !account.client.has_copy(item)
    }

    fn set_spent(&self, id: i64, size: u64) {
        if let Some(account) = lock(&self.state).find(id) {
            account.spent = Some(Spent {
                size: match account.spent {
                    Some(spent) if account.is_spent(spent.size) => spent.size.min(size),
                    _ => size,
                },
                at: Instant::now(),
                day: limit_day(unix_now()),
            });
        }
    }

    fn set_current(&self, id: i64) {
        let before = lock(&self.state).current.replace(id);
        if before != Some(id) {
            (self.switched)();
        }
    }
}

impl LinkSource for Accounts {
    fn link(&self, item: &PikPakItem, cancel: &CancelToken) -> Result<Grant, PikPakError> {
        let accounts = self.candidates(item);
        if accounts.is_empty() {
            return self.guest.link(item, cancel).map(Grant::from);
        }
        let several = accounts.len() > 1;
        let mut asked = Vec::new();
        let mut said = "PikPak refused a file of this size a moment ago".to_owned();
        // First the accounts that are not known to have too little left. How much PikPak wants
        // to be left is not known, so if there is none, all are asked.
        for sure in [true, false] {
            for account in &accounts {
                let client = &account.client;
                if asked.contains(&account.id)
                    || !client.signed_in()
                    || self.is_spent(account, item)
                    || (sure
                        && several
                        && !client.has_copy(item)
                        && client.falls_short(item, cancel))
                {
                    continue;
                }
                let claim = self.claim(account.id)?;
                asked.push(account.id);
                match client.link(item, cancel) {
                    Ok(link) => {
                        self.copies.release(item, Some(&client.user_id()));
                        self.set_current(account.id);
                        return Ok(Grant {
                            link,
                            account: several.then(|| account.label.clone()),
                            _claim: Some(claim),
                        });
                    }
                    Err(PikPakError::DailyLimit(reason)) => {
                        self.set_spent(account.id, item.size);
                        said = reason;
                    }
                    // Without a login it is no longer one of the accounts to use.
                    Err(PikPakError::LoginExpired) if several => {}
                    Err(error) => return Err(error),
                }
            }
        }
        if accounts.iter().any(|account| account.client.signed_in()) {
            Err(PikPakError::DailyLimit(said))
        } else {
            Err(PikPakError::LoginExpired)
        }
    }

    fn let_go(&self, item: &PikPakItem, how: OwnCopies) -> Result<(), PikPakError> {
        if let Some(first) = self.signed_in().first() {
            first.client.remember_copy(item);
        }
        self.copies.release(item, None);
        self.remove_copies(how).map(|_| ())
    }

    fn make_room(&self, how: OwnCopies) -> bool {
        // The drive that was found full is that of the account in use.
        self.current()
            .remove_copies(how)
            .is_ok_and(|removed| removed > 0)
    }

    fn offers(&self) -> Option<watch::Receiver<()>> {
        Some(self.offers.subscribe())
    }
}
