use super::*;
use lumia_plugin_api::{PluginCapability, PluginGeoCoordinates, PluginPermission};

fn manifest(version: &str) -> PluginManifest {
    PluginManifest {
        id: "lumia.raw".into(),
        name: "RAW".into(),
        version: version.into(),
        entry: "raw".into(),
        capabilities: vec![PluginCapability::Probe, PluginCapability::DecodePreview],
        permissions: vec![
            PluginPermission::ReadInputPath,
            PluginPermission::WriteTemporaryOutput,
        ],
        supported_inputs: vec!["image/x-camera-raw".into()],
        supported_extensions: vec!["dng".into()],
        supported_outputs: vec!["image/png".into()],
        contributions: Default::default(),
        assets: Vec::new(),
    }
}

#[test]
fn plugin_gps_metadata_preserves_map_coordinates() {
    let exif = plugin_exif(Some(PluginImageMetadata {
        geo_coordinates: Some(PluginGeoCoordinates {
            latitude: -33.856_784_4,
            longitude: 151.215_296_7,
            altitude_meters: Some(12.5),
        }),
        ..PluginImageMetadata::default()
    }));

    let coordinates = exif.gps_coordinates.unwrap();
    assert_eq!(coordinates.latitude_degrees(), -33.856_784_4);
    assert_eq!(coordinates.longitude_degrees(), 151.215_296_7);
    assert_eq!(exif.gps.as_deref(), Some("-33.856784, 151.215297, 12.5m"));
}

#[test]
fn cache_key_uses_sha256_and_includes_plugin_version() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("sample.dng");
    fs::write(&source, b"raw").unwrap();
    let a = preview_cache_key(&source, &manifest("1.0.0")).unwrap();
    let b = preview_cache_key(&source, &manifest("1.0.1")).unwrap();
    assert_eq!(a.len(), 64);
    assert_ne!(a, b);
}

#[test]
fn media_type_maps_jxl_jp2_psd_and_raw_correctly() {
    assert_eq!(media_type(Path::new("photo.jxl")), "image/jxl");
    assert_eq!(media_type(Path::new("scan.jp2")), "image/jp2");
    assert_eq!(
        media_type(Path::new("art.psd")),
        "image/vnd.adobe.photoshop"
    );
    assert_eq!(media_type(Path::new("raw.dng")), "image/x-camera-raw");
}

#[test]
fn output_contract_rejects_wrong_path_format_and_dimensions() {
    let output = PathBuf::from("expected.png");
    let result = DecodePreviewResult {
        output: lumia_plugin_api::ImageOutput {
            path: PathBuf::from("other.png"),
            media_type: Some("image/jpeg".into()),
        },
        width: 0,
        height: MAX_PREVIEW_SIDE + 1,
        format_name: Some("DNG".into()),
    };
    assert_eq!(
        validate_decode_result(&result, &output),
        Err(ProfessionalDecodeError::DecodeFailed)
    );
}

#[test]
fn sidecar_round_trip_and_prune_protect_recent_temp_files() {
    let directory = tempfile::tempdir().unwrap();
    let final_sidecar = directory.path().join("abc.meta.json");
    let sidecar = CachedProbeSidecar {
        width: Some(6000),
        height: Some(4000),
        format_name: Some("DNG".into()),
        metadata: None,
    };
    write_sidecar(directory.path(), "abc", &final_sidecar, &sidecar);
    assert_eq!(read_sidecar(&final_sidecar), Some(sidecar));

    let temp_file = directory.path().join("abc.123.tmp.png");
    fs::write(&temp_file, [0_u8; 64]).unwrap();
    let protected_png = directory.path().join("abc.png");
    fs::write(&protected_png, [1_u8; 64]).unwrap();
    let old_png = directory.path().join("old.png");
    fs::write(&old_png, [2_u8; 64]).unwrap();

    prune_cache_to(directory.path(), 64, &[&protected_png, &final_sidecar]).unwrap();
    assert!(temp_file.exists(), "fresh temp file must not be pruned");
    assert!(protected_png.exists(), "protected png must remain");
    assert!(!old_png.exists(), "old png should be evicted to fit budget");
}
