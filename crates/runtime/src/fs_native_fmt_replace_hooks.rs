// Deterministic fault-injection hooks for the identity-locked atomic
// rewrite path, and for reads that others may race. Compiled only under
// `#[cfg(test)]`; release builds use the stubs in the parent module.

use std::cell::RefCell;

pub(crate) type Hook = Box<dyn FnMut()>;

#[derive(Clone, Copy)]
#[allow(dead_code)] // unused variants document additional hook points.
pub(crate) enum HookPoint {
    BeforeCreateTemp,
    AfterCreateTemp,
    BeforeOpenPin,
    AfterWriteOut,
    DuringReread,
    AfterFirstReadChunk,
    BeforeRename,
    AfterOpenListDir,
    AfterStatProbe,
    AfterCappedChunk,
}

/// Program the deterministic outcome of the very first `fstat` on a
/// freshly created staging file. Exercised by the first-fstat unit tests.
#[derive(Clone, Copy)]
pub(crate) enum FirstFstatInjection {
    /// First call returns `EINTR`, second call falls through to the
    /// real syscall.
    EintrThenOk,
    /// Every call returns `EIO`, mirroring a flaky block device.
    PermanentEio,
}

#[derive(Default)]
pub(crate) struct Hooks {
    pub before_create_temp: Option<Hook>,
    pub after_create_temp: Option<Hook>,
    pub before_open_pin: Option<Hook>,
    pub after_write_out: Option<Hook>,
    pub during_reread: Option<Hook>,
    pub after_first_read_chunk: Option<Hook>,
    pub before_rename: Option<Hook>,
    pub after_open_list_dir: Option<Hook>,
    pub after_stat_probe: Option<Hook>,
    pub after_capped_chunk: Option<Hook>,
    pub candidate_name: Option<Vec<u8>>,
    pub inject_close_error: Option<libc::c_int>,
    pub first_fstat: Option<FirstFstatInjection>,
    pub first_fstat_calls: u32,
    pub first_fstat_armed: bool,
    pub cleanup_stat_errno: Option<libc::c_int>,
    pub inject_staging_acl: bool,
}

thread_local! {
    static HOOKS: RefCell<Hooks> = RefCell::new(Hooks::default());
}

pub(crate) fn set_hook(point: HookPoint, hook: Hook) {
    HOOKS.with(|cell| {
        let mut h = cell.borrow_mut();
        match point {
            HookPoint::BeforeCreateTemp => h.before_create_temp = Some(hook),
            HookPoint::AfterCreateTemp => h.after_create_temp = Some(hook),
            HookPoint::BeforeOpenPin => h.before_open_pin = Some(hook),
            HookPoint::AfterWriteOut => h.after_write_out = Some(hook),
            HookPoint::DuringReread => h.during_reread = Some(hook),
            HookPoint::AfterFirstReadChunk => h.after_first_read_chunk = Some(hook),
            HookPoint::BeforeRename => h.before_rename = Some(hook),
            HookPoint::AfterOpenListDir => h.after_open_list_dir = Some(hook),
            HookPoint::AfterStatProbe => h.after_stat_probe = Some(hook),
            HookPoint::AfterCappedChunk => h.after_capped_chunk = Some(hook),
        }
    });
}

/// Force the next `create_temp_file` to try this exact staging name
/// once before falling back to random suffixes.
pub(crate) fn set_candidate_name(name: &[u8]) {
    let mut v = Vec::with_capacity(name.len() + 1);
    v.extend_from_slice(name);
    v.push(0);
    HOOKS.with(|cell| cell.borrow_mut().candidate_name = Some(v));
}

pub(crate) fn take_candidate_name() -> Option<Vec<u8>> {
    HOOKS.with(|cell| cell.borrow_mut().candidate_name.take())
}

/// Make the explicit `close(tmp_fd)` return this errno without
/// running the real syscall's return path.
pub(crate) fn set_inject_close_error(e: libc::c_int) {
    HOOKS.with(|cell| cell.borrow_mut().inject_close_error = Some(e));
}

pub(crate) fn injected_close_error() -> Option<libc::c_int> {
    HOOKS.with(|cell| cell.borrow().inject_close_error)
}

pub(crate) fn set_inject_first_fstat(m: FirstFstatInjection) {
    HOOKS.with(|cell| {
        let mut h = cell.borrow_mut();
        h.first_fstat = Some(m);
        h.first_fstat_calls = 0;
    });
}

/// Arm the first-fstat hook so the next `fstat_fd_once` fires the
/// injection. `create_temp_file` calls this right before its
/// post-openat retry loop; no other spot does.
pub(crate) fn arm_first_fstat_hook() {
    HOOKS.with(|cell| cell.borrow_mut().first_fstat_armed = true);
}

/// Consume the next injected errno for the *post-create* first
/// `fstat`, or `None` when no hook is programmed or armed.
/// `EintrThenOk` returns `EINTR` on the first call and `None`
/// thereafter so the real syscall takes over; the real-syscall
/// fall-through also disarms the hook. `PermanentEio` fires once
/// and disarms (the caller surfaces `AfterCreateNoIdent` and no
/// further `fstat_fd_once` is reached within that attempt).
pub(crate) fn take_injected_first_fstat_errno() -> Option<libc::c_int> {
    HOOKS.with(|cell| {
        let mut h = cell.borrow_mut();
        if !h.first_fstat_armed {
            return None;
        }
        let mode = h.first_fstat?;
        h.first_fstat_calls = h.first_fstat_calls.saturating_add(1);
        match mode {
            FirstFstatInjection::EintrThenOk => {
                if h.first_fstat_calls == 1 {
                    Some(libc::EINTR)
                } else {
                    h.first_fstat_armed = false;
                    None
                }
            }
            FirstFstatInjection::PermanentEio => {
                h.first_fstat_armed = false;
                Some(libc::EIO)
            }
        }
    })
}

/// Reads the attempt counter without touching it. Tests assert the
/// production retry loop actually ran as many times as expected.
pub(crate) fn first_fstat_attempts() -> u32 {
    HOOKS.with(|cell| cell.borrow().first_fstat_calls)
}

/// Force `cleanup_temp_file`'s initial `fstatat` to return this
/// errno, so the `cleanup stat failed:` branch is reachable on
/// filesystems where DAC alone cannot engineer it.
pub(crate) fn set_inject_cleanup_stat_errno(e: libc::c_int) {
    HOOKS.with(|cell| cell.borrow_mut().cleanup_stat_errno = Some(e));
}

pub(crate) fn injected_cleanup_stat() -> Option<libc::c_int> {
    HOOKS.with(|cell| cell.borrow().cleanup_stat_errno)
}

/// Make the post-create staging-ACL probe report "extended ACL
/// present" once without running the real xattr/`acl_get_fd_np`
/// syscall. Flipped back to `false` once consumed so only the
/// post-create probe sees it — later probes (pin reverify, pre-rename)
/// stay real.
pub(crate) fn set_inject_staging_acl() {
    HOOKS.with(|cell| cell.borrow_mut().inject_staging_acl = true);
}

pub(crate) fn take_injected_staging_acl() -> bool {
    HOOKS.with(|cell| {
        let mut h = cell.borrow_mut();
        let v = h.inject_staging_acl;
        h.inject_staging_acl = false;
        v
    })
}

pub(crate) fn clear_hooks() {
    HOOKS.with(|cell| *cell.borrow_mut() = Hooks::default());
}

pub(crate) fn fire(which: &'static str) {
    HOOKS.with(|cell| {
        let mut h = cell.borrow_mut();
        let slot = match which {
            "before_create_temp" => &mut h.before_create_temp,
            "after_create_temp" => &mut h.after_create_temp,
            "before_open_pin" => &mut h.before_open_pin,
            "after_write_out" => &mut h.after_write_out,
            "during_reread" => &mut h.during_reread,
            "after_first_read_chunk" => &mut h.after_first_read_chunk,
            "before_rename" => &mut h.before_rename,
            "after_open_list_dir" => &mut h.after_open_list_dir,
            "after_stat_probe" => &mut h.after_stat_probe,
            "after_capped_chunk" => &mut h.after_capped_chunk,
            _ => return,
        };
        if let Some(f) = slot.as_mut() {
            f();
        }
    });
}
