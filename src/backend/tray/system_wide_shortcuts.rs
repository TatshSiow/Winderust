use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::{mpsc, Arc, OnceLock},
    time::Duration,
};

use rust_i18n::t;
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{
            RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_F1,
        },
        WindowsAndMessaging::{PostMessageW, WM_APP},
    },
};

use crate::{
    application::diagnostics,
    config::{ShortcutAction, SystemWideShortcut, SystemWideShortcutKey},
};

pub(super) const WM_UPDATE_SHORTCUTS: u32 = WM_APP + 3;
pub(super) const FIRST_REGISTRATION_ID: i32 = 1;
const LAST_REGISTRATION_ID: i32 = 0xbfff;
const PREPARE_TIMEOUT: Duration = Duration::from_millis(250);

pub(crate) type GlobalShortcuts = BTreeMap<ShortcutAction, SystemWideShortcut>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShortcutError {
    Conflict(ShortcutAction),
    Unavailable,
    Windows(ShortcutAction, u32),
}

impl ShortcutError {
    pub(crate) fn localized(self) -> String {
        match self {
            Self::Conflict(action) => t!(
                "settings.system_wide_shortcut_conflict",
                action = action.label()
            ),
            Self::Unavailable => t!("settings.system_wide_shortcut_unavailable"),
            Self::Windows(action, code) => {
                t!(
                    "settings.system_wide_shortcut_failed",
                    action = action.label(),
                    code = code
                )
            }
        }
        .into_owned()
    }
}

pub(super) enum RegistrationMode {
    Atomic { previous: GlobalShortcuts },
    BestEffort,
}

impl RegistrationMode {
    fn tolerates_failure(&self, action: ShortcutAction, shortcut: SystemWideShortcut) -> bool {
        match self {
            Self::Atomic { previous } => previous.get(&action) == Some(&shortcut),
            Self::BestEffort => true,
        }
    }
}

#[derive(Clone, Copy)]
enum Decision {
    Commit,
    Cancel,
}

pub(super) struct Prepare {
    requested: GlobalShortcuts,
    mode: RegistrationMode,
    decision: Arc<OnceLock<Decision>>,
    reply: mpsc::SyncSender<Result<Option<ShortcutError>, ShortcutError>>,
}

pub(crate) struct PreparedShortcuts {
    hwnd: HWND,
    decision: Arc<OnceLock<Decision>>,
    pub(super) requested: GlobalShortcuts,
    pub(super) warning: Option<ShortcutError>,
}

impl PreparedShortcuts {
    pub(crate) fn commit(self) {
        self.finish(Decision::Commit);
    }

    fn finish(&self, decision: Decision) {
        // Subsequent owner dispatch observes the decision even if the message queue is full.
        if self.decision.set(decision).is_ok() && !wake(self.hwnd) {
            diagnostics::error(
                "tray.shortcut.wake_failed",
                "Could not wake the tray window to reconcile system-wide shortcuts.",
            );
        }
    }
}

impl Drop for PreparedShortcuts {
    fn drop(&mut self) {
        self.finish(Decision::Cancel);
    }
}

pub(super) fn prepare(
    hwnd: HWND,
    inbox: &mpsc::SyncSender<Prepare>,
    requested: GlobalShortcuts,
    mode: RegistrationMode,
) -> Result<PreparedShortcuts, ShortcutError> {
    let (reply, response) = mpsc::sync_channel(1);
    let mut pending = PreparedShortcuts {
        hwnd,
        decision: Arc::default(),
        requested,
        warning: None,
    };
    inbox
        .try_send(Prepare {
            requested: pending.requested.clone(),
            mode,
            decision: Arc::clone(&pending.decision),
            reply,
        })
        .map_err(|_| ShortcutError::Unavailable)?;
    if !wake(hwnd) {
        return Err(ShortcutError::Unavailable);
    }
    pending.warning = response
        .recv_timeout(PREPARE_TIMEOUT)
        .map_err(|_| ShortcutError::Unavailable)??;
    Ok(pending)
}

fn wake(hwnd: HWND) -> bool {
    // SAFETY: this wake posts no pointers. Windows rejects an invalid window handle.
    unsafe { PostMessageW(hwnd, WM_UPDATE_SHORTCUTS, 0, 0) != 0 }
}

struct Registration {
    hwnd: HWND,
    id: i32,
    shortcut: SystemWideShortcut,
    modifiers: u32,
    key: u32,
}

impl Registration {
    fn new(
        hwnd: HWND,
        id: i32,
        action: ShortcutAction,
        shortcut: SystemWideShortcut,
    ) -> Result<Self, ShortcutError> {
        let (ctrl, alt, shift) = shortcut.modifiers();
        let modifiers = [(ctrl, MOD_CONTROL), (alt, MOD_ALT), (shift, MOD_SHIFT)]
            .into_iter()
            .filter_map(|(enabled, modifier)| enabled.then_some(modifier))
            .fold(0, |combined, modifier| combined | modifier);
        let key = match shortcut.key() {
            SystemWideShortcutKey::Character(value) => u32::from(value),
            SystemWideShortcutKey::Function(value) => u32::from(VK_F1) + u32::from(value) - 1,
        };
        // SAFETY: the tray thread owns hwnd, and the identifier and chord use Win32's allowed range.
        if unsafe { RegisterHotKey(hwnd, id, modifiers | MOD_NOREPEAT, key) } == 0 {
            // SAFETY: GetLastError immediately follows the failed registration on its caller thread.
            let error = unsafe { GetLastError() };
            return Err(if error == ERROR_HOTKEY_ALREADY_REGISTERED {
                ShortcutError::Conflict(action)
            } else {
                ShortcutError::Windows(action, error)
            });
        }
        Ok(Self {
            hwnd,
            id,
            shortcut,
            modifiers,
            key,
        })
    }

    fn matches_message(&self, id: WPARAM, chord: LPARAM) -> bool {
        let chord = chord as u32;
        id == self.id as usize
            && (chord & 0xffff & !MOD_NOREPEAT) == self.modifiers
            && (chord >> 16) == self.key
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: the tray thread drops each owned registration before destroying its window.
        if unsafe { UnregisterHotKey(self.hwnd, self.id) } == 0 {
            // SAFETY: GetLastError immediately follows the failed unregistration on its caller thread.
            let error = unsafe { GetLastError() };
            diagnostics::error(
                "tray.shortcut.unregister_failed",
                format_args!("Could not release shortcut {}: {error}.", self.id),
            );
        }
    }
}

struct StagedShortcuts {
    accepted: GlobalShortcuts,
    additions: Vec<Registration>,
    decision: Arc<OnceLock<Decision>>,
}

struct Owner {
    inbox: mpsc::Receiver<Prepare>,
    active: Vec<(ShortcutAction, Registration)>,
    staged: Option<StagedShortcuts>,
    next_id: i32,
}

impl Owner {
    fn reconcile(&mut self) {
        let Some(mut pending) = self
            .staged
            .take_if(|pending| pending.decision.get().is_some())
        else {
            return;
        };
        if matches!(pending.decision.get(), Some(Decision::Commit)) {
            pending
                .additions
                .extend(self.active.drain(..).map(|(_, registration)| registration));
            for (action, shortcut) in pending.accepted {
                let Some(index) = pending
                    .additions
                    .iter()
                    .position(|item| item.shortcut == shortcut)
                else {
                    unreachable!("The accepted shortcut must have a native registration");
                };
                self.active
                    .push((action, pending.additions.swap_remove(index)));
            }
        }
    }

    fn stage(
        &mut self,
        hwnd: HWND,
        request: &Prepare,
    ) -> Result<Option<ShortcutError>, ShortcutError> {
        if self.staged.is_some() {
            return Err(ShortcutError::Unavailable);
        }
        let mut accepted = GlobalShortcuts::new();
        let mut additions = Vec::new();
        let mut warning = None;
        for (&action, &shortcut) in &request.requested {
            if accepted.values().any(|accepted| *accepted == shortcut) {
                return Err(ShortcutError::Conflict(action));
            }
            // Reuse live chords when their action changes, so swapping bindings needs no gap.
            if !self
                .active
                .iter()
                .any(|(_, active)| active.shortcut == shortcut)
            {
                let id = self.next_registration_id(&additions);
                match Registration::new(hwnd, id, action, shortcut) {
                    Ok(registration) => additions.push(registration),
                    Err(error) if request.mode.tolerates_failure(action, shortcut) => {
                        warning.get_or_insert(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            accepted.insert(action, shortcut);
        }
        self.staged = Some(StagedShortcuts {
            accepted,
            additions,
            decision: Arc::clone(&request.decision),
        });
        Ok(warning)
    }

    fn next_registration_id(&mut self, additions: &[Registration]) -> i32 {
        loop {
            let id = self.next_id;
            self.next_id = if id == LAST_REGISTRATION_ID {
                FIRST_REGISTRATION_ID
            } else {
                id + 1
            };
            if self.active.iter().all(|(_, active)| active.id != id)
                && additions.iter().all(|item| item.id != id)
            {
                return id;
            }
        }
    }

    fn process(&mut self, hwnd: HWND) {
        self.reconcile();
        while let Ok(request) = self.inbox.try_recv() {
            if request.decision.get().is_none() {
                let result = self.stage(hwnd, &request);
                let _ = request.reply.send(result);
            }
            self.reconcile();
        }
    }
}

thread_local! {
    static OWNER: RefCell<Option<Owner>> = const { RefCell::new(None) };
}

pub(super) fn start(inbox: mpsc::Receiver<Prepare>) {
    OWNER.with_borrow_mut(|owner| {
        *owner = Some(Owner {
            inbox,
            active: Vec::new(),
            staged: None,
            next_id: FIRST_REGISTRATION_ID,
        });
    });
}

pub(super) fn stop() {
    OWNER.with_borrow_mut(|owner| *owner = None);
}

pub(super) fn update(hwnd: HWND) {
    OWNER.with_borrow_mut(|owner| {
        if let Some(owner) = owner {
            owner.process(hwnd);
        }
    });
}

pub(super) fn reconcile_pending() {
    OWNER.with(|slot| {
        let Ok(mut slot) = slot.try_borrow_mut() else {
            return;
        };
        if let Some(owner) = &mut *slot {
            owner.reconcile();
        }
    });
}

pub(super) fn action_for_message(id: WPARAM, chord: LPARAM) -> Option<ShortcutAction> {
    OWNER.with_borrow_mut(|owner| {
        let owner = owner.as_mut()?;
        owner.reconcile();
        owner
            .active
            .iter()
            .find_map(|(action, active)| active.matches_message(id, chord).then_some(*action))
    })
}
