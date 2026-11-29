//! The GDK functions this area's headers declare that the main export table did not answer:
//! the rest of XUser, XSystem's diagnostics, the XAccessibility speech-to-text set, the
//! XNetworking configuration/statistics trio, XGameActivation, and the front panel.
//!
//! A function missing from `xgameruntime::exports()` falls to the automatic stub, which answers
//! the DLL's default `E_NOTIMPL` – and a `bool` return then reads as TRUE. That is how a title
//! came to believe a front panel display existed (GDK 261000, xfrontpaneldisplay.h):
//! `XFrontPanelIsSupported` was absent, `E_NOTIMPL` as `bool` is true. Every function here
//! answers the documented failure for a device without the feature (or the documented value
//! where the offline answer is known), zeroes its out-params, and logs its first call.
//!
//! (contract: GDK 261000 headers XUser.h, XSystem.h, XAccessibility.h, XNetworking.h,
//! XGameActivation.h, xfrontpaneldisplay.h)

#![allow(non_snake_case)]

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use super::taskqueue::RegistrationToken;
use super::xasync::{begin_with, XAsyncBlock, XAsyncGetResult, XAsyncGetStatus};
use super::{XUserRegisterForDeviceAssociationChanged, XUserUnregisterForDeviceAssociationChanged};
use crate::util::{E_INVALIDARG, E_NOT_SUPPORTED, HRESULT, S_OK};

/// "The requested user was not found." (GDK 261000, XGameErr.h: E_GAMEUSER_USER_NOT_FOUND)
pub const E_GAMEUSER_USER_NOT_FOUND: HRESULT = 0x8924_5104u32 as i32;

/// Every function here, in the table's order. `store::functions()` carries the XStore family
/// (class slots and named exports are the same functions there).
pub fn exports() -> Vec<(&'static str, usize)> {
    let mut v = crate::hle_exports![
        // XUser – the rest of the header's family
        XUserAddByIdWithUiAsync,
        XUserAddByIdWithUiResult,
        XUserIsSignOutPresent,
        XUserSignOutAsync,
        XUserSignOutResult,
        XUserGetGamerPictureAsync,
        XUserGetGamerPictureResultSize,
        XUserGetGamerPictureResult,
        XUserResolvePrivilegeWithUiAsync,
        XUserResolvePrivilegeWithUiResult,
        XUserResolveIssueWithUiAsync,
        XUserResolveIssueWithUiResult,
        XUserResolveIssueWithUiUtf16Async,
        XUserResolveIssueWithUiUtf16Result,
        XUserGetSignOutDeferral,
        XUserCloseSignOutDeferralHandle,
        XUserRegisterForDeviceAssociationChanged,
        XUserUnregisterForDeviceAssociationChanged,
        XUserGetDefaultAudioEndpointUtf16,
        XUserRegisterForDefaultAudioEndpointUtf16Changed,
        XUserUnregisterForDefaultAudioEndpointUtf16Changed,
        XUserIsStoreUser,
        XUserPlatformRemoteConnectSetEventHandlers,
        XUserPlatformRemoteConnectCancelPrompt,
        XUserPlatformSpopPromptSetEventHandlers,
        XUserPlatformSpopPromptComplete,
        // XSystem
        XSystemHandleTrack,
        XSystemIsHandleValid,
        XSystemGetRuntimeInfo,
        XSystemAllowFullDownloadBandwidth,
        // XAccessibility – speech to text
        XSpeechToTextSetPositionHint,
        XSpeechToTextSendString,
        XSpeechToTextBeginHypothesisString,
        XSpeechToTextUpdateHypothesisString,
        XSpeechToTextFinalizeHypothesisString,
        XSpeechToTextCancelHypothesisString,
        // XNetworking – configuration and statistics
        // XGameActivation
        XGameActivationRegisterForEvent,
        XGameActivationUnregisterForEvent,
        XGameActivationAcceptPendingInvite,
        // front panel (devkit display)
        XFrontPanelIsSupported,
        XFrontPanelGetButtonStates,
        XFrontPanelGetLightStates,
        XFrontPanelSetLightStates,
        XFrontPanelGetScreenDimensions,
        XFrontPanelGetScreenPixelFormat,
        XFrontPanelSetDisplayName,
        XFrontPanelPresentBuffer,
    ];
    v.extend(super::store::functions());
    v
}

// ---------------------------------------------------------------------------------------
// shared: one log line per function, the way the automatic stub logged its first call
// ---------------------------------------------------------------------------------------

fn warn_once(name: &'static str, answer: &str) {
    static SEEN: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    if SEEN.lock().unwrap().insert(name) {
        crate::xlog_warn!("{name}: {answer}");
    }
}

/// A callback registration that never fires offline: one token space for every family here.
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(0x5843_4C01);
static TOKENS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// A new registration token, valid for the process lifetime.
pub fn register_token() -> u64 {
    let t = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    TOKENS.lock().unwrap().push(t);
    t
}

/// True when `token` was one of ours and is now gone: `XTaskQueueUnregister*` answers.
pub fn unregister_token(token: u64) -> bool {
    let mut g = TOKENS.lock().unwrap();
    match g.iter().position(|&t| t == token) {
        Some(i) => {
            g.remove(i);
            true
        }
        None => false,
    }
}

/// Complete the caller's async call with `hr`: the operation fails, so no result exists.
unsafe fn fail_async(b: *mut XAsyncBlock, identity: usize, hr: HRESULT) -> HRESULT {
    if b.is_null() {
        return E_INVALIDARG;
    }
    begin_with(b, identity, move || Err(hr))
}

// ---------------------------------------------------------------------------------------
// XUser – the rest of the family
// ---------------------------------------------------------------------------------------

/// `XUserAddOptions` is a closed flag set: None | AddDefaultUserSilently | AllowGuests |
/// AddDefaultUserAllowingUI (GDK 261000, XUser.h). An unknown bit is a caller bug.
pub const XUSER_ADD_OPTIONS_ALL: u32 = 0x01 | 0x02 | 0x04;

static USER_ADD_BY_ID: u8 = 0;

pub unsafe extern "system" fn XUserAddByIdWithUiAsync(user_id: u64, b: *mut XAsyncBlock) -> HRESULT {
    let _ = user_id;
    warn_once("XUserAddByIdWithUiAsync", "no Xbox Live sign-in offline (E_GAMEUSER_USER_NOT_FOUND)");
    fail_async(b, &USER_ADD_BY_ID as *const u8 as usize, E_GAMEUSER_USER_NOT_FOUND)
}

pub unsafe extern "system" fn XUserAddByIdWithUiResult(b: *mut XAsyncBlock, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    *out = std::ptr::null_mut();
    XAsyncGetResult(b, &USER_ADD_BY_ID as *const u8 as *const c_void, std::mem::size_of::<usize>(), out as *mut c_void, std::ptr::null_mut())
}

/// Sign-out UI exists for an Xbox Live account the console is signed into; the offline user
/// has none to offer, so nothing is pending.
pub unsafe extern "system" fn XUserIsSignOutPresent() -> bool {
    false
}

static USER_SIGN_OUT: u8 = 0;

/// The one local user is the runtime's own: it can not be signed out (the handle stays valid
/// for the process), so the call fails instead of pretending the user left.
pub unsafe extern "system" fn XUserSignOutAsync(user: *mut c_void, b: *mut XAsyncBlock) -> HRESULT {
    if !super::valid_user(user) {
        return E_INVALIDARG;
    }
    warn_once("XUserSignOutAsync", "the local offline user can not sign out (E_NOT_SUPPORTED)");
    fail_async(b, &USER_SIGN_OUT as *const u8 as usize, E_NOT_SUPPORTED)
}

pub unsafe extern "system" fn XUserSignOutResult(b: *mut XAsyncBlock) -> HRESULT {
    XAsyncGetStatus(b, false)
}

static USER_PICTURE: u8 = 0;

/// `XUserGamerPictureSize`: Small 64x64, Medium 208x208, Large 424x424, ExtraLarge 1080x1080
/// (GDK 261000, XUser.h). The picture is an Xbox Live profile image; offline there is none.
pub unsafe extern "system" fn XUserGetGamerPictureAsync(user: *mut c_void, picture_size: u32, b: *mut XAsyncBlock) -> HRESULT {
    if !super::valid_user(user) || picture_size > 3 {
        return E_INVALIDARG;
    }
    warn_once("XUserGetGamerPictureAsync", "no Xbox Live gamer picture offline (E_NOT_SUPPORTED)");
    fail_async(b, &USER_PICTURE as *const u8 as usize, E_NOT_SUPPORTED)
}

pub unsafe extern "system" fn XUserGetGamerPictureResultSize(b: *mut XAsyncBlock, size: *mut usize) -> HRESULT {
    if size.is_null() {
        return E_INVALIDARG;
    }
    *size = 0;
    XAsyncGetStatus(b, false)
}

pub unsafe extern "system" fn XUserGetGamerPictureResult(b: *mut XAsyncBlock, buffer_size: usize, buffer: *mut c_void, used: *mut usize) -> HRESULT {
    if !used.is_null() {
        *used = 0;
    }
    XAsyncGetResult(b, &USER_PICTURE as *const u8 as *const c_void, buffer_size, buffer, std::ptr::null_mut())
}

/// `XUserPrivilege`: 185 CrossPlay, 188 Clubs, 189 Sessions, 190 Broadcast, 196
/// ManageProfilePrivacy, 198 GameDvr, 203 MultiplayerParties, 207 CloudManageSession, 208
/// CloudJoinSession, 209 CloudSavedGames, 220 SocialNetworkSharing, 247 UserGeneratedContent,
/// 252 Communications, 254 Multiplayer, 255 AddFriends (GDK 261000, XUser.h).
pub const XUSER_PRIVILEGES: [u32; 15] = [185, 188, 189, 190, 196, 198, 203, 207, 208, 209, 220, 247, 252, 254, 255];
/// `XUserPrivilegeDenyReason`: None 0, PurchaseRequired 1, Restricted 2, Banned 3, Unknown -1.
pub const XUSER_PRIVILEGE_DENY_UNKNOWN: u32 = 0xFFFF_FFFF;

/// The local user is an unrestricted adult with a local profile: no privilege is denied by a
/// family restriction or a ban, so every documented privilege is granted and the deny reason
/// is None. (The service-side checks – purchase state, live restrictions – do not exist here.)
static USER_RESOLVE_PRIVILEGE: u8 = 0;
static USER_RESOLVE_ISSUE: u8 = 0;
static USER_RESOLVE_ISSUE_UTF16: u8 = 0;

pub unsafe extern "system" fn XUserResolvePrivilegeWithUiAsync(user: *mut c_void, options: u32, privilege: u32, b: *mut XAsyncBlock) -> HRESULT {
    if !super::valid_user(user) || options & !0x01 != 0 || !XUSER_PRIVILEGES.contains(&privilege) {
        return E_INVALIDARG;
    }
    warn_once("XUserResolvePrivilegeWithUiAsync", "no account UI offline (E_NOT_SUPPORTED)");
    fail_async(b, &USER_RESOLVE_PRIVILEGE as *const u8 as usize, E_NOT_SUPPORTED)
}

pub unsafe extern "system" fn XUserResolvePrivilegeWithUiResult(b: *mut XAsyncBlock) -> HRESULT {
    XAsyncGetStatus(b, false)
}

pub unsafe extern "system" fn XUserResolveIssueWithUiAsync(user: *mut c_void, url: *const u8, b: *mut XAsyncBlock) -> HRESULT {
    let _ = url;
    if !super::valid_user(user) {
        return E_INVALIDARG;
    }
    warn_once("XUserResolveIssueWithUiAsync", "no account UI offline (E_NOT_SUPPORTED)");
    fail_async(b, &USER_RESOLVE_ISSUE as *const u8 as usize, E_NOT_SUPPORTED)
}

pub unsafe extern "system" fn XUserResolveIssueWithUiResult(b: *mut XAsyncBlock) -> HRESULT {
    XAsyncGetStatus(b, false)
}

pub unsafe extern "system" fn XUserResolveIssueWithUiUtf16Async(user: *mut c_void, url: *const u16, b: *mut XAsyncBlock) -> HRESULT {
    let _ = url;
    if !super::valid_user(user) {
        return E_INVALIDARG;
    }
    warn_once("XUserResolveIssueWithUiUtf16Async", "no account UI offline (E_NOT_SUPPORTED)");
    fail_async(b, &USER_RESOLVE_ISSUE_UTF16 as *const u8 as usize, E_NOT_SUPPORTED)
}

pub unsafe extern "system" fn XUserResolveIssueWithUiUtf16Result(b: *mut XAsyncBlock) -> HRESULT {
    XAsyncGetStatus(b, false)
}

/// `XUserSignOutDeferralHandle`: holding it keeps the user signed in until it is closed. The
/// local user never signs out, so the guarantee holds while the handle is open.
static SIGN_OUT_DEFERRAL: u8 = 0;

pub unsafe extern "system" fn XUserGetSignOutDeferral(out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    warn_once("XUserGetSignOutDeferral", "the local user can not sign out: the deferral is always held");
    *out = (&SIGN_OUT_DEFERRAL as *const u8) as *mut c_void;
    S_OK
}

pub unsafe extern "system" fn XUserCloseSignOutDeferralHandle(_deferral: *mut c_void) {}

/// A store user is an account bought from the Store; the local user is not one.
pub unsafe extern "system" fn XUserIsStoreUser(user: *mut c_void) -> bool {
    let _ = user;
    false
}

/// `XUserAudioEndpointMaxUtf16Count` (56): the documented buffer size, terminators included.
pub const XUSER_AUDIO_ENDPOINT_MAX_UTF16_COUNT: usize = 56;

/// The default communication endpoint comes from the shell's audio settings; this runtime
/// has no per-user endpoint to report.
pub unsafe extern "system" fn XUserGetDefaultAudioEndpointUtf16(user: u64, kind: u32, count: usize, buf: *mut u16, used: *mut usize) -> HRESULT {
    if kind > 1 {
        return E_INVALIDARG;
    }
    if user != super::LOCAL_ID {
        return E_GAMEUSER_USER_NOT_FOUND;
    }
    if !used.is_null() {
        *used = 0;
    }
    if !buf.is_null() && count > 0 {
        *buf = 0;
    }
    warn_once("XUserGetDefaultAudioEndpointUtf16", "no per-user communication endpoint offline (E_NOT_SUPPORTED)");
    E_NOT_SUPPORTED
}

pub unsafe extern "system" fn XUserRegisterForDefaultAudioEndpointUtf16Changed(_queue: *mut c_void, _ctx: *mut c_void, cb: usize, token: *mut RegistrationToken) -> HRESULT {
    if token.is_null() || cb == 0 {
        return E_INVALIDARG;
    }
    (*token).token = register_token();
    S_OK
}

pub unsafe extern "system" fn XUserUnregisterForDefaultAudioEndpointUtf16Changed(token: RegistrationToken, _wait: bool) -> bool {
    unregister_token(token.token)
}

pub unsafe extern "system" fn XUserPlatformRemoteConnectSetEventHandlers(_queue: *mut c_void, handlers: *mut c_void) -> HRESULT {
    if handlers.is_null() {
        return E_INVALIDARG;
    }
    warn_once("XUserPlatformRemoteConnectSetEventHandlers", "no remote-connect prompts offline");
    S_OK
}

pub unsafe extern "system" fn XUserPlatformRemoteConnectCancelPrompt(_operation: *mut c_void) -> HRESULT {
    S_OK
}

pub unsafe extern "system" fn XUserPlatformSpopPromptSetEventHandlers(_queue: *mut c_void, handler: usize, _ctx: *mut c_void) -> HRESULT {
    if handler == 0 {
        return E_INVALIDARG;
    }
    warn_once("XUserPlatformSpopPromptSetEventHandlers", "no sign-in prompts offline");
    S_OK
}

pub unsafe extern "system" fn XUserPlatformSpopPromptComplete(_operation: *mut c_void, _result: u32) -> HRESULT {
    S_OK
}

// ---------------------------------------------------------------------------------------
// XSystem
// ---------------------------------------------------------------------------------------

/// Handle tracking is a diagnostic hook: this runtime has no handle table to report from, and
/// a registration that sees nothing is the truth here.
pub unsafe extern "system" fn XSystemHandleTrack(callback: usize, _context: *mut c_void) -> HRESULT {
    if callback == 0 {
        return E_INVALIDARG;
    }
    warn_once("XSystemHandleTrack", "no handle notifications from this runtime");
    S_OK
}

/// True for the handles this runtime created: the local user, a task queue, the store context
/// (offline mode) and an open package mount. A handle from a family that does not register
/// here (game save, package installation) answers false, which is what a title's diagnostic
/// check reads.
pub unsafe extern "system" fn XSystemIsHandleValid(handle: *mut c_void) -> bool {
    if handle.is_null() {
        return false;
    }
    if super::valid_user(handle) || super::taskqueue::queue_from(handle).is_some() || super::store::is_context(handle) || super::is_mount(handle) {
        return true;
    }
    warn_once("XSystemIsHandleValid", "a handle this runtime does not track answered false");
    false
}

/// `XSystemRuntimeInfo`: runtimeVersion + availableVersion (GDK 261000, XSystem.h).
pub unsafe extern "system" fn XSystemGetRuntimeInfo() -> super::XSystemRuntimeInfo {
    let v = super::XVersion { major: 10, minor: 0, build: 25398, revision: 0 };
    super::XSystemRuntimeInfo { runtime_version: v, available_version: v }
}

/// Download throttling belongs to the console's network stack; there is nothing to enable.
pub unsafe extern "system" fn XSystemAllowFullDownloadBandwidth(enable: bool) {
    let _ = enable;
}

// ---------------------------------------------------------------------------------------
// XAccessibility – speech to text
// ---------------------------------------------------------------------------------------

/// Speech to text is a platform service this runtime does not provide; the title keeps its
/// own captions path. `XSpeechToTextPositionHint` is 0..=7 and `XSpeechToTextType` is 0..=1
/// (GDK 261000, XAccessibility.h).
pub unsafe extern "system" fn XSpeechToTextSetPositionHint(position: u32) -> HRESULT {
    if position > 7 {
        return E_INVALIDARG;
    }
    warn_once("XSpeechToTextSetPositionHint", "speech to text is not available (E_NOT_SUPPORTED)");
    E_NOT_SUPPORTED
}

pub unsafe extern "system" fn XSpeechToTextSendString(_speaker: *const u8, _content: *const u8, kind: u32) -> HRESULT {
    if kind > 1 {
        return E_INVALIDARG;
    }
    E_NOT_SUPPORTED
}

pub unsafe extern "system" fn XSpeechToTextBeginHypothesisString(_speaker: *const u8, _content: *const u8, kind: u32, hypothesis_id: *mut u32) -> HRESULT {
    if kind > 1 {
        return E_INVALIDARG;
    }
    if !hypothesis_id.is_null() {
        *hypothesis_id = 0;
    }
    E_NOT_SUPPORTED
}

pub unsafe extern "system" fn XSpeechToTextUpdateHypothesisString(_id: u32, _content: *const u8) -> HRESULT {
    E_NOT_SUPPORTED
}

pub unsafe extern "system" fn XSpeechToTextFinalizeHypothesisString(_id: u32, _content: *const u8) -> HRESULT {
    E_NOT_SUPPORTED
}

pub unsafe extern "system" fn XSpeechToTextCancelHypothesisString(_id: u32) -> HRESULT {
    E_NOT_SUPPORTED
}

// ---------------------------------------------------------------------------------------
// XNetworking – configuration and statistics
// ---------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------

/// Activations (protocol, file, invite) arrive from the shell; offline the title gets none,
/// and a registration that never fires is the truth.
pub unsafe extern "system" fn XGameActivationRegisterForEvent(_queue: *mut c_void, _ctx: *mut c_void, cb: usize, token: *mut RegistrationToken) -> HRESULT {
    if token.is_null() || cb == 0 {
        return E_INVALIDARG;
    }
    (*token).token = register_token();
    warn_once("XGameActivationRegisterForEvent", "no shell activations offline");
    S_OK
}

pub unsafe extern "system" fn XGameActivationUnregisterForEvent(token: RegistrationToken, _wait: bool) -> bool {
    unregister_token(token.token)
}

pub unsafe extern "system" fn XGameActivationAcceptPendingInvite(invite_uri: *const u8) -> HRESULT {
    if invite_uri.is_null() {
        return E_INVALIDARG;
    }
    warn_once("XGameActivationAcceptPendingInvite", "no pending invite to accept offline (E_NOT_SUPPORTED)");
    E_NOT_SUPPORTED
}

// ---------------------------------------------------------------------------------------
// XFrontPanel – a devkit display this runtime does not have
// ---------------------------------------------------------------------------------------

/// The one answer a title must get when there is no panel: `IsSupported` false. When it was
/// absent, the automatic stub's E_NOTIMPL read as true and a title rendered into a panel that
/// does not exist.
pub unsafe extern "system" fn XFrontPanelIsSupported() -> bool {
    warn_once("XFrontPanelIsSupported", "no front panel display on this device: false");
    false
}

/// `XFrontPanelButton` / `XFrontPanelLight` are u32 flag sets; `XFrontPanelGetScreenDimensions`
/// reports height then width (GDK 261000, xfrontpaneldisplay.h). Without a panel every call
/// fails with E_NOT_SUPPORTED and writes its out-params.
fn no_panel(name: &'static str) -> HRESULT {
    warn_once(name, "no front panel display on this device (E_NOT_SUPPORTED)");
    E_NOT_SUPPORTED
}

pub unsafe extern "system" fn XFrontPanelGetButtonStates(buttons: *mut u32) -> HRESULT {
    if buttons.is_null() {
        return E_INVALIDARG;
    }
    *buttons = 0;
    no_panel("XFrontPanelGetButtonStates")
}

pub unsafe extern "system" fn XFrontPanelGetLightStates(lights: *mut u32) -> HRESULT {
    if lights.is_null() {
        return E_INVALIDARG;
    }
    *lights = 0;
    no_panel("XFrontPanelGetLightStates")
}

pub unsafe extern "system" fn XFrontPanelSetLightStates(_lights: u32) -> HRESULT {
    no_panel("XFrontPanelSetLightStates")
}

pub unsafe extern "system" fn XFrontPanelGetScreenDimensions(height: *mut u32, width: *mut u32) -> HRESULT {
    if height.is_null() || width.is_null() {
        return E_INVALIDARG;
    }
    *height = 0;
    *width = 0;
    no_panel("XFrontPanelGetScreenDimensions")
}

pub unsafe extern "system" fn XFrontPanelGetScreenPixelFormat(pixel_format: *mut u32) -> HRESULT {
    if pixel_format.is_null() {
        return E_INVALIDARG;
    }
    *pixel_format = 0; // DXGI_FORMAT_UNKNOWN
    no_panel("XFrontPanelGetScreenPixelFormat")
}

pub unsafe extern "system" fn XFrontPanelSetDisplayName(display_name: *const u8) -> HRESULT {
    if display_name.is_null() {
        return E_INVALIDARG;
    }
    no_panel("XFrontPanelSetDisplayName")
}

pub unsafe extern "system" fn XFrontPanelPresentBuffer(buffer_size: u32, buffer: *const u8) -> HRESULT {
    if buffer.is_null() && buffer_size != 0 {
        return E_INVALIDARG;
    }
    no_panel("XFrontPanelPresentBuffer")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The families this area owns: every function the GDK table gives them must be a named
    /// export, or a title's import lands on the automatic stub (E_NOTIMPL, which a `bool`
    /// return reads as true). The table is the GDK's own xgameruntime.lib in 261000.
    const OWNED_FAMILIES: &[&str] = &[
        "XUser",
        "XSystem",
        "XNetworking",
        "XGameActivation",
        "XStore",
        "XSpeechToText",
        "XClosedCaption",
        "XHighContrast",
        "XAsync",
        "XTaskQueue",
        "XThread",
        "XGameRuntime",
    ];

    #[test]
    fn every_gdk_table_function_of_this_area_is_exported() {
        let table: std::collections::HashMap<&str, usize> = super::super::exports().into_iter().collect();
        let missing: Vec<&str> = super::super::gdk_table::API
            .iter()
            .map(|r| r.0)
            .filter(|n| OWNED_FAMILIES.iter().any(|family| n.starts_with(family)))
            .filter(|n| !table.contains_key(n))
            .collect();
        assert!(missing.is_empty(), "the GDK table's functions of this area are not exported: {missing:?}");
    }

    /// The front panel family is devkit-only: xgameruntime.lib does not carry it, so the
    /// table test above cannot see it. All eight are named in xfrontpaneldisplay.h.
    #[test]
    fn every_front_panel_function_is_exported() {
        let table: std::collections::HashMap<&str, usize> = super::super::exports().into_iter().collect();
        for name in [
            "XFrontPanelIsSupported",
            "XFrontPanelGetButtonStates",
            "XFrontPanelGetLightStates",
            "XFrontPanelSetLightStates",
            "XFrontPanelGetScreenDimensions",
            "XFrontPanelGetScreenPixelFormat",
            "XFrontPanelSetDisplayName",
            "XFrontPanelPresentBuffer",
        ] {
            assert!(table.contains_key(name), "{name} is not exported");
        }
    }

    /// The absence of a panel must read as `false`, never as the stub's E_NOTIMPL (uint32
    /// 0x80004001 is nonzero, so a title took it for true), and the rest of the family must
    /// answer E_NOT_SUPPORTED with its out-params written.
    #[test]
    fn a_device_without_a_front_panel_says_so() {
        unsafe {
            assert!(!XFrontPanelIsSupported());
            let mut buttons = u32::MAX;
            assert_eq!(XFrontPanelGetButtonStates(&mut buttons), E_NOT_SUPPORTED);
            assert_eq!(buttons, 0);
            let mut lights = u32::MAX;
            assert_eq!(XFrontPanelGetLightStates(&mut lights), E_NOT_SUPPORTED);
            assert_eq!(lights, 0);
            assert_eq!(XFrontPanelSetLightStates(1), E_NOT_SUPPORTED);
            let (mut height, mut width) = (u32::MAX, u32::MAX);
            assert_eq!(XFrontPanelGetScreenDimensions(&mut height, &mut width), E_NOT_SUPPORTED);
            assert_eq!((height, width), (0, 0));
            let mut format = u32::MAX;
            assert_eq!(XFrontPanelGetScreenPixelFormat(&mut format), E_NOT_SUPPORTED);
            assert_eq!(format, 0);
            assert_eq!(XFrontPanelSetDisplayName(c"name".as_ptr() as *const u8), E_NOT_SUPPORTED);
            assert_eq!(XFrontPanelPresentBuffer(0, std::ptr::null()), E_NOT_SUPPORTED);
            // a null out-param is a caller bug, not a silent success
            assert_eq!(XFrontPanelGetButtonStates(std::ptr::null_mut()), E_INVALIDARG);
        }
    }

    #[test]
    fn xsystem_runtime_info_has_the_headers_shape() {
        assert_eq!(std::mem::size_of::<super::super::XSystemRuntimeInfo>(), 16);
        let info = unsafe { XSystemGetRuntimeInfo() };
        assert_eq!((info.runtime_version.major, info.runtime_version.minor), (10, 0));
        assert_eq!(info.runtime_version.build, info.available_version.build);
    }



    #[test]
    fn registration_tokens_are_unique_and_unregister_once() {
        let a = register_token();
        let b = register_token();
        assert_ne!(a, b);
        assert!(unregister_token(a));
        assert!(!unregister_token(a));
        assert!(unregister_token(b));
    }


    /// The speech-to-text calls are not there: the title must see a failure, and the
    /// hypothesis id must not be left holding garbage.
    #[test]
    fn speech_to_text_is_not_available() {
        unsafe {
            assert_eq!(XSpeechToTextSetPositionHint(0), E_NOT_SUPPORTED);
            assert_eq!(XSpeechToTextSetPositionHint(8), E_INVALIDARG);
            assert_eq!(XSpeechToTextSendString(c"a".as_ptr() as *const u8, c"b".as_ptr() as *const u8, 0), E_NOT_SUPPORTED);
            let mut id = u32::MAX;
            assert_eq!(XSpeechToTextBeginHypothesisString(c"a".as_ptr() as *const u8, c"b".as_ptr() as *const u8, 0, &mut id), E_NOT_SUPPORTED);
            assert_eq!(id, 0);
            assert_eq!(XSpeechToTextUpdateHypothesisString(1, c"b".as_ptr() as *const u8), E_NOT_SUPPORTED);
            assert_eq!(XSpeechToTextFinalizeHypothesisString(1, c"b".as_ptr() as *const u8), E_NOT_SUPPORTED);
            assert_eq!(XSpeechToTextCancelHypothesisString(1), E_NOT_SUPPORTED);
        }
    }
}
