//! The `ThumbnailProvider` COM object: an `IUnknown` implementation that also
//! exposes `IInitializeWithStream` and `IThumbnailProvider`. Split from
//! `com.rs`, which keeps the DLL entry points and the class factory.
//!
//! `IInitializeWithStream::Initialize` and `IThumbnailProvider::GetThumbnail`
//! both sit at vtable slot 3 (each interface starts with IUnknown's slots
//! 0-2), so a single combined vtable cannot serve both. The object therefore
//! carries one vtable per interface.

use std::mem::{offset_of, size_of};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use windows_sys::core::{IID_IUnknown, GUID, HRESULT};
use windows_sys::Win32::Foundation::{E_FAIL, E_NOINTERFACE, S_OK};
use windows_sys::Win32::Graphics::Gdi::HBITMAP;
use windows_sys::Win32::UI::Shell::WTS_ALPHATYPE;

use super::{
    catch_hresult, catch_u32, decrement_counter, decrement_ref_count, guid_eq, read_stream_to_end,
    IID_IINITIALIZE_WITH_STREAM, IID_ITHUMBNAIL_PROVIDER, MAX_SVG_BYTES, OBJECT_COUNT,
};
use crate::{dib, render};

// --- `ThumbnailProvider` object --------------------------------------------

#[repr(C)]
pub(super) struct ThumbnailProvider {
    // The shell reads the vtable pointer through the raw COM object pointer;
    // safe Rust never touches these fields, so silence the dead-code lint.
    //
    // `IInitializeWithStream::Initialize` and `IThumbnailProvider::GetThumbnail`
    // both sit at vtable slot 3 (each interface starts with IUnknown's slots
    // 0-2), so a single combined vtable cannot serve both. The object instead
    // exposes two interface pointers, each with its own vtable:
    //   * the base pointer (offset 0) is `IInitializeWithStream`;
    //   * `IThumbnailProvider` is reached through `provider_vtable` at a fixed
    //     offset, and its IUnknown/`GetThumbnail` methods convert back to the
    //     base pointer before operating.
    #[allow(dead_code)]
    pub(super) init_vtable: &'static IInitializeWithStreamVtbl,
    #[allow(dead_code)]
    pub(super) provider_vtable: &'static ThumbnailProviderVtbl,
    ref_count: AtomicU32,
    svg_bytes: Mutex<Option<Vec<u8>>>,
}

const _: () = assert!(offset_of!(ThumbnailProvider, init_vtable) == 0);
const _: () = assert!(offset_of!(ThumbnailProvider, provider_vtable) == size_of::<usize>());

/// `IInitializeWithStream` vtable: `IUnknown` (slots 0-2), then `Initialize`
/// (slot 3). The shell's first contact with the provider goes through this
/// interface pointer (the base object).
#[repr(C)]
pub(super) struct IInitializeWithStreamVtbl {
    query_interface: unsafe extern "system" fn(
        this: *mut ThumbnailProvider,
        riid: *const GUID,
        ppv: *mut *mut core::ffi::c_void,
    ) -> HRESULT,
    add_ref: unsafe extern "system" fn(this: *mut ThumbnailProvider) -> u32,
    release: unsafe extern "system" fn(this: *mut ThumbnailProvider) -> u32,
    initialize: unsafe extern "system" fn(
        this: *mut ThumbnailProvider,
        stream: *mut core::ffi::c_void,
        grf_mode: u32,
    ) -> HRESULT,
}

/// `IThumbnailProvider` vtable: `IUnknown` (slots 0-2), then `GetThumbnail`
/// (slot 3). `this` is the interface pointer (the address of the
/// `provider_vtable` field), not the base object pointer.
#[repr(C)]
pub(super) struct ThumbnailProviderVtbl {
    query_interface: unsafe extern "system" fn(
        this: *mut core::ffi::c_void,
        riid: *const GUID,
        ppv: *mut *mut core::ffi::c_void,
    ) -> HRESULT,
    add_ref: unsafe extern "system" fn(this: *mut core::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(this: *mut core::ffi::c_void) -> u32,
    get_thumbnail: unsafe extern "system" fn(
        this: *mut core::ffi::c_void,
        cx: u32,
        phbmp: *mut HBITMAP,
        pdw_alpha: *mut WTS_ALPHATYPE,
    ) -> HRESULT,
}

static IINITIALIZE_WITH_STREAM_VTABLE: IInitializeWithStreamVtbl = IInitializeWithStreamVtbl {
    query_interface: thumbnail_query_interface,
    add_ref: thumbnail_add_ref,
    release: thumbnail_release,
    initialize: thumbnail_initialize,
};

static THUMBNAIL_PROVIDER_VTABLE: ThumbnailProviderVtbl = ThumbnailProviderVtbl {
    query_interface: provider_query_interface,
    add_ref: provider_add_ref,
    release: provider_release,
    get_thumbnail: provider_get_thumbnail,
};

impl ThumbnailProvider {
    pub(super) fn new() -> Box<Self> {
        OBJECT_COUNT.fetch_add(1, Ordering::SeqCst);
        Box::new(Self {
            init_vtable: &IINITIALIZE_WITH_STREAM_VTABLE,
            provider_vtable: &THUMBNAIL_PROVIDER_VTABLE,
            ref_count: AtomicU32::new(1),
            svg_bytes: Mutex::new(None),
        })
    }
}

/// Recover the base `ThumbnailProvider` from an `IThumbnailProvider` interface
/// pointer, which points at the `provider_vtable` field.
unsafe fn provider_to_base(provider_ptr: *mut core::ffi::c_void) -> *mut ThumbnailProvider {
    // SAFETY: `provider_ptr` is non-null and was produced by
    // `thumbnail_query_interface` as the address of the `provider_vtable`
    // field, so subtracting its offset lands on the base object.
    unsafe {
        let offset = offset_of!(ThumbnailProvider, provider_vtable) as isize;
        (provider_ptr as *mut u8).offset(-offset) as *mut ThumbnailProvider
    }
}

pub(super) unsafe extern "system" fn thumbnail_query_interface(
    this: *mut ThumbnailProvider,
    riid: *const GUID,
    ppv: *mut *mut core::ffi::c_void,
) -> HRESULT {
    catch_hresult(|| {
        // SAFETY: we validate `this`, `riid`, and `ppv` for null before use.
        unsafe {
            if !ppv.is_null() {
                *ppv = ptr::null_mut();
            }
            if this.is_null() || riid.is_null() || ppv.is_null() {
                return E_FAIL;
            }
            let iid = &*riid;
            if guid_eq(iid, &IID_IUnknown) || guid_eq(iid, &IID_IINITIALIZE_WITH_STREAM) {
                (*this).ref_count.fetch_add(1, Ordering::SeqCst);
                *ppv = this as *mut core::ffi::c_void;
                S_OK
            } else if guid_eq(iid, &IID_ITHUMBNAIL_PROVIDER) {
                (*this).ref_count.fetch_add(1, Ordering::SeqCst);
                // The two interfaces disagree on slot 3, so hand back a distinct
                // pointer into the object carrying `IThumbnailProvider`'s vtable.
                *ppv = ptr::addr_of_mut!((*this).provider_vtable) as *mut core::ffi::c_void;
                S_OK
            } else {
                E_NOINTERFACE
            }
        }
    })
}

unsafe extern "system" fn thumbnail_add_ref(this: *mut ThumbnailProvider) -> u32 {
    catch_u32(|| {
        if this.is_null() {
            return 0;
        }
        // SAFETY: `this` is a non-null `ThumbnailProvider*` while the caller
        // holds a reference.
        unsafe {
            (*this)
                .ref_count
                .fetch_add(1, Ordering::SeqCst)
                .saturating_add(1)
        }
    })
}

pub(super) unsafe extern "system" fn thumbnail_release(this: *mut ThumbnailProvider) -> u32 {
    catch_u32(|| {
        if this.is_null() {
            return 0;
        }
        // SAFETY: see `thumbnail_add_ref`; this is the matching release.
        let Some(remaining) = (unsafe { decrement_ref_count(&(*this).ref_count) }) else {
            return 0;
        };
        if remaining == 0 {
            decrement_counter(&OBJECT_COUNT);
            // SAFETY: the object was created with `Box::into_raw` and its last
            // reference is now gone.
            unsafe { drop(Box::from_raw(this)) };
        }
        remaining
    })
}

pub(super) unsafe extern "system" fn thumbnail_initialize(
    this: *mut ThumbnailProvider,
    stream: *mut core::ffi::c_void,
    _grf_mode: u32,
) -> HRESULT {
    catch_hresult(|| {
        if this.is_null() || stream.is_null() {
            return E_FAIL;
        }
        let bytes = match read_stream_to_end(stream, MAX_SVG_BYTES) {
            Ok(bytes) => bytes,
            Err(()) => return E_FAIL,
        };
        // SAFETY: `this` is a non-null `ThumbnailProvider*` while the caller
        // holds a reference; `Mutex` synchronizes access across COM threads.
        unsafe {
            match (*this).svg_bytes.lock() {
                Ok(mut slot) => {
                    *slot = Some(bytes);
                    S_OK
                }
                Err(_) => E_FAIL,
            }
        }
    })
}

unsafe extern "system" fn thumbnail_get_thumbnail(
    this: *mut ThumbnailProvider,
    cx: u32,
    phbmp: *mut HBITMAP,
    pdw_alpha: *mut WTS_ALPHATYPE,
) -> HRESULT {
    catch_hresult(|| {
        // SAFETY: we validate `this`, `phbmp`, and `pdw_alpha` for null first.
        unsafe {
            if !phbmp.is_null() {
                *phbmp = ptr::null_mut();
            }
            if this.is_null() || phbmp.is_null() || pdw_alpha.is_null() {
                return E_FAIL;
            }
            let guard = match (*this).svg_bytes.lock() {
                Ok(guard) => guard,
                Err(_) => return E_FAIL,
            };
            let Some(bytes) = guard.as_deref() else {
                return E_FAIL;
            };
            let rendered = match render::svg_bytes_to_rgba(bytes, cx) {
                Ok(rendered) => rendered,
                Err(_) => return E_FAIL,
            };
            let (bitmap, alpha_type) = match dib::rgba_to_hbitmap(
                rendered.width,
                rendered.height,
                &rendered.premultiplied_rgba,
            ) {
                Ok(result) => result,
                Err(()) => return E_FAIL,
            };
            *phbmp = bitmap;
            *pdw_alpha = alpha_type;
            S_OK
        }
    })
}

// --- `IThumbnailProvider` interface ----------------------------------------

// These methods receive the `IThumbnailProvider` interface pointer, which is
// the address of the `provider_vtable` field rather than the base object. They
// convert back to the base and forward to the shared implementations above.

pub(super) unsafe extern "system" fn provider_query_interface(
    provider_ptr: *mut core::ffi::c_void,
    riid: *const GUID,
    ppv: *mut *mut core::ffi::c_void,
) -> HRESULT {
    catch_hresult(|| {
        if !ppv.is_null() {
            // SAFETY: caller supplied a non-null out pointer.
            unsafe { *ppv = ptr::null_mut() };
        }
        if provider_ptr.is_null() || riid.is_null() || ppv.is_null() {
            return E_FAIL;
        }
        // SAFETY: `provider_ptr` is a non-null interface pointer handed out by
        // `thumbnail_query_interface`.
        unsafe { thumbnail_query_interface(provider_to_base(provider_ptr), riid, ppv) }
    })
}

unsafe extern "system" fn provider_add_ref(provider_ptr: *mut core::ffi::c_void) -> u32 {
    catch_u32(|| {
        if provider_ptr.is_null() {
            return 0;
        }
        // SAFETY: see `provider_query_interface`.
        unsafe { thumbnail_add_ref(provider_to_base(provider_ptr)) }
    })
}

pub(super) unsafe extern "system" fn provider_release(provider_ptr: *mut core::ffi::c_void) -> u32 {
    catch_u32(|| {
        if provider_ptr.is_null() {
            return 0;
        }
        // SAFETY: see `provider_query_interface`; the pointer stays valid while
        // the caller holds a reference.
        unsafe { thumbnail_release(provider_to_base(provider_ptr)) }
    })
}

pub(super) unsafe extern "system" fn provider_get_thumbnail(
    provider_ptr: *mut core::ffi::c_void,
    cx: u32,
    phbmp: *mut HBITMAP,
    pdw_alpha: *mut WTS_ALPHATYPE,
) -> HRESULT {
    catch_hresult(|| {
        if !phbmp.is_null() {
            // SAFETY: caller supplied a non-null out pointer.
            unsafe { *phbmp = ptr::null_mut() };
        }
        if provider_ptr.is_null() || phbmp.is_null() || pdw_alpha.is_null() {
            return E_FAIL;
        }
        // SAFETY: see `provider_query_interface`; `cx`/`phbmp`/`pdw_alpha`
        // mirror the arguments of `thumbnail_get_thumbnail`.
        unsafe { thumbnail_get_thumbnail(provider_to_base(provider_ptr), cx, phbmp, pdw_alpha) }
    })
}
