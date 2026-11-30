//! Hand-rolled COM plumbing for the SVG thumbnail provider.
//!
//! Windows ships no built-in SVG thumbnail support, so Explorer loads this DLL
//! in-process (`explorer.exe` for small thumbnails, `dllhost.exe` for large
//! ones) through the `IThumbnailProvider` interface. The shell feeds us the
//! file contents as an `IStream` via `IInitializeWithStream`, then calls
//! `GetThumbnail` for the pixel data.
//!
//! `windows-sys` exposes raw Win32 signatures but no COM interface vtables, so
//! the few interfaces we need (a client view of `IStream`, our provider, and
//! its `IClassFactory`) are declared by hand. Every entry point is defensive:
//! every exported and vtable callback runs inside `catch_unwind` so panics
//! never unwind across FFI into the shell process.

use std::mem::offset_of;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::core::{IID_IUnknown, GUID, HRESULT};
use windows_sys::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, S_FALSE, S_OK,
};

mod provider;
#[cfg(test)]
mod tests;

use self::provider::{thumbnail_query_interface, thumbnail_release, ThumbnailProvider};

/// Our COM class id. Lumia registers this CLSID in the registry; the shell
/// `CoCreateInstance`s it whenever it needs a thumbnail for `.svg`/`.svgz`.
const CLSID_SVG_THUMBNAIL: GUID = GUID::from_u128(0x0f6f22c8_3077_4b32_a61c_7738e61f242b);

const IID_ICLASS_FACTORY: GUID = GUID::from_u128(0x00000001_0000_0000_c000_000000000046);
const IID_IINITIALIZE_WITH_STREAM: GUID = GUID::from_u128(0xb824b49d_22ac_4161_ac8a_9916e8fa3f7f);
const IID_ITHUMBNAIL_PROVIDER: GUID = GUID::from_u128(0xe357fccd_a995_4576_b01f_234630154e96);

/// Refuse to buffer more than this many SVG bytes coming from a stream.
const MAX_SVG_BYTES: usize = 16 * 1024 * 1024;

/// Outstanding objects (providers + class factories) and `LockServer` holds.
/// Both must reach zero before the shell may unload the DLL.
static OBJECT_COUNT: AtomicU32 = AtomicU32::new(0);
static LOCK_COUNT: AtomicU32 = AtomicU32::new(0);

pub(super) fn catch_hresult(f: impl FnOnce() -> HRESULT) -> HRESULT {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(E_FAIL)
}

pub(super) fn catch_u32(f: impl FnOnce() -> u32) -> u32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(0)
}

pub(super) fn decrement_ref_count(counter: &AtomicU32) -> Option<u32> {
    counter
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
            current.checked_sub(1)
        })
        .ok()
        .map(|previous| previous - 1)
}

pub(super) fn decrement_counter(counter: &AtomicU32) {
    let _ = counter.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
        Some(current.saturating_sub(1))
    });
}

fn guid_eq(left: &GUID, right: &GUID) -> bool {
    left.data1 == right.data1
        && left.data2 == right.data2
        && left.data3 == right.data3
        && left.data4 == right.data4
}

/// COM entry point: hand out an `IClassFactory` for our CLSID.
#[unsafe(no_mangle)]
pub extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut core::ffi::c_void,
) -> HRESULT {
    catch_hresult(|| {
        // SAFETY: we validate every raw pointer for null before dereferencing.
        unsafe {
            if !ppv.is_null() {
                *ppv = ptr::null_mut();
            }
            if rclsid.is_null() || riid.is_null() || ppv.is_null() {
                return E_FAIL;
            }
            if !guid_eq(&*rclsid, &CLSID_SVG_THUMBNAIL) {
                return CLASS_E_CLASSNOTAVAILABLE;
            }
            let factory = Box::into_raw(ClassFactory::new());
            let result = class_factory_query_interface(factory, riid, ppv);
            if result != S_OK {
                decrement_counter(&OBJECT_COUNT);
                drop(Box::from_raw(factory));
            } else {
                // Hand the caller its reference and drop the factory's initial one
                // so the object dies when the caller releases it.
                class_factory_release(factory);
            }
            result
        }
    })
}

/// The DLL may unload once no objects or class-factory locks are outstanding.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    catch_hresult(|| {
        if OBJECT_COUNT.load(Ordering::SeqCst) == 0 && LOCK_COUNT.load(Ordering::SeqCst) == 0 {
            S_OK
        } else {
            S_FALSE
        }
    })
}

// --- Client-side `IStream` -------------------------------------------------

type IStreamRead = unsafe extern "system" fn(
    stream: *mut core::ffi::c_void,
    pv: *mut core::ffi::c_void,
    cb: u32,
    pcb_read: *mut u32,
) -> HRESULT;

/// The portion of `IStream`'s vtable we touch. `Read` is slot 3, right after
/// the three `IUnknown` methods; the remaining ten slots are never called.
#[repr(C)]
struct IStreamVtbl {
    query_interface: *const core::ffi::c_void,
    add_ref: *const core::ffi::c_void,
    release: *const core::ffi::c_void,
    read: IStreamRead,
    _rest: [*const core::ffi::c_void; 10],
}

/// Read the entire contents of `stream` into memory, bailing out past
/// `max_bytes`.
fn read_stream_to_end(stream: *mut core::ffi::c_void, max_bytes: usize) -> Result<Vec<u8>, ()> {
    if stream.is_null() {
        return Err(());
    }
    // SAFETY: the shell hands us a valid `IStream*`; its first member is the
    // vtable pointer, whose `Read` slot we call below.
    let vtable_ptr = unsafe { *(stream as *const *const IStreamVtbl) };
    if vtable_ptr.is_null() {
        return Err(());
    }
    let read = unsafe { (*vtable_ptr).read };

    let mut contents = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let mut got = 0u32;
        // SAFETY: `stream` and the buffer pointer are valid for the call; the
        // callee writes at most `chunk.len()` bytes and reports `got`.
        let result = unsafe {
            read(
                stream,
                chunk.as_mut_ptr() as *mut core::ffi::c_void,
                chunk.len() as u32,
                &mut got,
            )
        };
        if result != S_OK && result != S_FALSE {
            return Err(());
        }
        let got = got as usize;
        if got > chunk.len() {
            return Err(());
        }
        if got == 0 {
            break;
        }
        if contents.len().saturating_add(got) > max_bytes {
            return Err(());
        }
        contents.extend_from_slice(&chunk[..got]);
        if result == S_FALSE {
            break;
        }
    }
    Ok(contents)
}

// --- `IClassFactory` object -------------------------------------------------

#[repr(C)]
struct ClassFactory {
    // See `ThumbnailProvider::vtable`.
    #[allow(dead_code)]
    vtable: &'static ClassFactoryVtbl,
    ref_count: AtomicU32,
}

const _: () = assert!(offset_of!(ClassFactory, vtable) == 0);

#[repr(C)]
struct ClassFactoryVtbl {
    query_interface: unsafe extern "system" fn(
        this: *mut ClassFactory,
        riid: *const GUID,
        ppv: *mut *mut core::ffi::c_void,
    ) -> HRESULT,
    add_ref: unsafe extern "system" fn(this: *mut ClassFactory) -> u32,
    release: unsafe extern "system" fn(this: *mut ClassFactory) -> u32,
    create_instance: unsafe extern "system" fn(
        this: *mut ClassFactory,
        outer: *mut core::ffi::c_void,
        riid: *const GUID,
        ppv: *mut *mut core::ffi::c_void,
    ) -> HRESULT,
    lock_server: unsafe extern "system" fn(this: *mut ClassFactory, f_lock: i32) -> HRESULT,
}

static CLASS_FACTORY_VTABLE: ClassFactoryVtbl = ClassFactoryVtbl {
    query_interface: class_factory_query_interface,
    add_ref: class_factory_add_ref,
    release: class_factory_release,
    create_instance: class_factory_create_instance,
    lock_server: class_factory_lock_server,
};

impl ClassFactory {
    fn new() -> Box<Self> {
        OBJECT_COUNT.fetch_add(1, Ordering::SeqCst);
        Box::new(Self {
            vtable: &CLASS_FACTORY_VTABLE,
            ref_count: AtomicU32::new(1),
        })
    }
}

unsafe extern "system" fn class_factory_query_interface(
    this: *mut ClassFactory,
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
            if guid_eq(iid, &IID_IUnknown) || guid_eq(iid, &IID_ICLASS_FACTORY) {
                (*this).ref_count.fetch_add(1, Ordering::SeqCst);
                *ppv = this as *mut core::ffi::c_void;
                S_OK
            } else {
                E_NOINTERFACE
            }
        }
    })
}

unsafe extern "system" fn class_factory_add_ref(this: *mut ClassFactory) -> u32 {
    catch_u32(|| {
        if this.is_null() {
            return 0;
        }
        // SAFETY: `this` is a non-null `ClassFactory*` while the caller holds
        // a reference.
        unsafe {
            (*this)
                .ref_count
                .fetch_add(1, Ordering::SeqCst)
                .saturating_add(1)
        }
    })
}

unsafe extern "system" fn class_factory_release(this: *mut ClassFactory) -> u32 {
    catch_u32(|| {
        if this.is_null() {
            return 0;
        }
        // SAFETY: see `class_factory_add_ref`.
        let Some(remaining) = (unsafe { decrement_ref_count(&(*this).ref_count) }) else {
            return 0;
        };
        if remaining == 0 {
            decrement_counter(&OBJECT_COUNT);
            // SAFETY: the factory was created with `Box::into_raw` and its last
            // reference is now gone.
            unsafe { drop(Box::from_raw(this)) };
        }
        remaining
    })
}

unsafe extern "system" fn class_factory_create_instance(
    this: *mut ClassFactory,
    outer: *mut core::ffi::c_void,
    riid: *const GUID,
    ppv: *mut *mut core::ffi::c_void,
) -> HRESULT {
    catch_hresult(|| {
        // SAFETY: we validate raw COM pointers for null before dereferencing.
        unsafe {
            if !ppv.is_null() {
                *ppv = ptr::null_mut();
            }
            if this.is_null() || riid.is_null() || ppv.is_null() {
                return E_FAIL;
            }
            // Aggregation is not supported.
            if !outer.is_null() {
                return CLASS_E_NOAGGREGATION;
            }
            let provider = Box::into_raw(ThumbnailProvider::new());
            let result = thumbnail_query_interface(provider, riid, ppv);
            if result == S_OK {
                // Hand the caller its reference and drop the factory's initial one
                // so the object dies when the caller releases it.
                thumbnail_release(provider);
            } else {
                decrement_counter(&OBJECT_COUNT);
                drop(Box::from_raw(provider));
            }
            result
        }
    })
}

unsafe extern "system" fn class_factory_lock_server(
    this: *mut ClassFactory,
    f_lock: i32,
) -> HRESULT {
    catch_hresult(|| {
        if this.is_null() {
            return E_FAIL;
        }
        if f_lock != 0 {
            LOCK_COUNT.fetch_add(1, Ordering::SeqCst);
        } else {
            decrement_counter(&LOCK_COUNT);
        }
        S_OK
    })
}
