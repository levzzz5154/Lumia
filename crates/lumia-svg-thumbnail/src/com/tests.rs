use std::mem::{offset_of, size_of};

use super::provider::{
    provider_get_thumbnail, provider_query_interface, provider_release, thumbnail_initialize,
};
use super::*;

fn release_factory(ppv: *mut core::ffi::c_void) {
    let factory = ppv as *mut ClassFactory;
    // SAFETY: `ppv` came from `DllGetClassObject`, which returned a factory
    // with a single reference owned by the caller.
    unsafe { class_factory_release(factory) };
}

#[test]
fn com_objects_have_expected_repr_c_vtable_offsets() {
    assert_eq!(offset_of!(ClassFactory, vtable), 0);
    assert_eq!(offset_of!(ThumbnailProvider, init_vtable), 0);
    assert_eq!(
        offset_of!(ThumbnailProvider, provider_vtable),
        size_of::<usize>()
    );
}

#[test]
fn ref_count_decrement_does_not_underflow() {
    let count = AtomicU32::new(1);
    assert_eq!(decrement_ref_count(&count), Some(0));
    assert_eq!(decrement_ref_count(&count), None);
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn null_pointers_fail_safely() {
    let mut ppv = ptr::null_mut();
    assert_eq!(
        unsafe { class_factory_query_interface(ptr::null_mut(), &IID_IUnknown, &mut ppv) },
        E_FAIL
    );
    assert_eq!(unsafe { class_factory_add_ref(ptr::null_mut()) }, 0);
    assert_eq!(unsafe { class_factory_release(ptr::null_mut()) }, 0);
    assert_eq!(unsafe { provider_release(ptr::null_mut()) }, 0);
    assert_eq!(
        unsafe { thumbnail_initialize(ptr::null_mut(), ptr::null_mut(), 0) },
        E_FAIL
    );
    assert_eq!(
        unsafe { provider_get_thumbnail(ptr::null_mut(), 64, ptr::null_mut(), ptr::null_mut()) },
        E_FAIL
    );
}

#[test]
fn rejects_unknown_clsid() {
    let unknown = GUID::from_u128(0x11111111_2222_3333_4444_555555555555);
    let mut ppv = ptr::null_mut();
    let result = DllGetClassObject(&unknown, &IID_ICLASS_FACTORY, &mut ppv);
    assert_eq!(result, CLASS_E_CLASSNOTAVAILABLE);
    assert!(ppv.is_null());
}

#[test]
fn returns_class_factory_for_known_clsid() {
    let mut ppv = ptr::null_mut();
    let result = DllGetClassObject(&CLSID_SVG_THUMBNAIL, &IID_ICLASS_FACTORY, &mut ppv);
    assert_eq!(result, S_OK);
    assert!(!ppv.is_null());
    release_factory(ppv);
}

#[test]
fn factory_creates_provider_and_rejects_aggregation() {
    let mut ppv = ptr::null_mut();
    let result = DllGetClassObject(&CLSID_SVG_THUMBNAIL, &IID_ICLASS_FACTORY, &mut ppv);
    assert_eq!(result, S_OK);
    let factory = ppv as *mut ClassFactory;

    // Creating a provider object returns a live `IThumbnailProvider`.
    let mut provider = ptr::null_mut();
    let result = unsafe {
        class_factory_create_instance(
            factory,
            ptr::null_mut(),
            &IID_ITHUMBNAIL_PROVIDER,
            &mut provider,
        )
    };
    assert_eq!(result, S_OK);
    assert!(!provider.is_null());
    // SAFETY: `provider` is the caller's reference on the interface.
    unsafe { provider_release(provider) };

    // Aggregation is not supported.
    let mut rejected = ptr::null_mut();
    let result = unsafe {
        class_factory_create_instance(
            factory,
            1 as *mut core::ffi::c_void,
            &IID_ITHUMBNAIL_PROVIDER,
            &mut rejected,
        )
    };
    assert_eq!(result, CLASS_E_NOAGGREGATION);
    assert!(rejected.is_null());

    release_factory(ppv);
}

#[test]
fn provider_surfaces_all_interfaces() {
    let mut ppv = ptr::null_mut();
    let result = DllGetClassObject(&CLSID_SVG_THUMBNAIL, &IID_ICLASS_FACTORY, &mut ppv);
    assert_eq!(result, S_OK);
    let factory = ppv as *mut ClassFactory;

    let mut provider = ptr::null_mut();
    let result = unsafe {
        class_factory_create_instance(
            factory,
            ptr::null_mut(),
            &IID_IINITIALIZE_WITH_STREAM,
            &mut provider,
        )
    };
    assert_eq!(result, S_OK);

    // QueryInterface round-trips to `IThumbnailProvider` on the same object.
    // `IThumbnailProvider` carries its own vtable, so its interface pointer
    // differs from the base `IInitializeWithStream` pointer, but IUnknown
    // identity and refcounting are shared across both.
    let provider_ptr = provider as *mut ThumbnailProvider;
    let mut provider_interface = ptr::null_mut();
    let result = unsafe {
        thumbnail_query_interface(
            provider_ptr,
            &IID_ITHUMBNAIL_PROVIDER,
            &mut provider_interface,
        )
    };
    assert_eq!(result, S_OK);
    assert_ne!(provider_interface, provider);

    // IUnknown queried through the `IThumbnailProvider` pointer resolves
    // back to the same base object.
    let mut unknown = ptr::null_mut();
    let result =
        unsafe { provider_query_interface(provider_interface, &IID_IUnknown, &mut unknown) };
    assert_eq!(result, S_OK);
    assert_eq!(unknown, provider);

    // SAFETY: both references are released below.
    unsafe { provider_release(provider_interface) };
    unsafe { thumbnail_release(provider_ptr) };

    release_factory(ppv);
}

#[repr(C)]
struct FakeStream {
    vtable: &'static IStreamVtbl,
    data: &'static [u8],
    offset: usize,
    return_s_false_on_short: bool,
    force_error: Option<HRESULT>,
    spoofed_got: Option<u32>,
}

unsafe extern "system" fn fake_stream_read(
    stream: *mut core::ffi::c_void,
    pv: *mut core::ffi::c_void,
    cb: u32,
    pcb_read: *mut u32,
) -> HRESULT {
    let stream = unsafe { &mut *(stream as *mut FakeStream) };
    if let Some(error) = stream.force_error {
        unsafe { *pcb_read = 0 };
        return error;
    }
    if let Some(spoofed) = stream.spoofed_got {
        unsafe { *pcb_read = spoofed };
        return S_OK;
    }
    let remaining = &stream.data[stream.offset..];
    let to_copy = remaining.len().min(cb as usize);
    unsafe {
        ptr::copy_nonoverlapping(remaining.as_ptr(), pv as *mut u8, to_copy);
        *pcb_read = to_copy as u32;
    }
    stream.offset += to_copy;
    if to_copy < cb as usize && stream.return_s_false_on_short {
        S_FALSE
    } else {
        S_OK
    }
}

static FAKE_STREAM_VTBL: IStreamVtbl = IStreamVtbl {
    query_interface: ptr::null(),
    add_ref: ptr::null(),
    release: ptr::null(),
    read: fake_stream_read,
    _rest: [ptr::null(); 10],
};

#[test]
fn read_stream_accepts_s_false_and_rejects_errors_or_bogus_lengths() {
    let mut stream = FakeStream {
        vtable: &FAKE_STREAM_VTBL,
        data: b"<svg/>",
        offset: 0,
        return_s_false_on_short: true,
        force_error: None,
        spoofed_got: None,
    };
    let read = read_stream_to_end(&mut stream as *mut FakeStream as *mut _, 1024).unwrap();
    assert_eq!(read, b"<svg/>");

    let mut failing = FakeStream {
        vtable: &FAKE_STREAM_VTBL,
        data: b"<svg/>",
        offset: 0,
        return_s_false_on_short: false,
        force_error: Some(E_FAIL),
        spoofed_got: None,
    };
    assert!(read_stream_to_end(&mut failing as *mut FakeStream as *mut _, 1024).is_err());

    let mut oversized_got = FakeStream {
        vtable: &FAKE_STREAM_VTBL,
        data: b"<svg/>",
        offset: 0,
        return_s_false_on_short: false,
        force_error: None,
        spoofed_got: Some(u32::MAX),
    };
    assert!(read_stream_to_end(&mut oversized_got as *mut FakeStream as *mut _, 1024).is_err());
}
