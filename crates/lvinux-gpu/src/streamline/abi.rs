//! The part of NVIDIA Streamline's C ABI this crate calls (SDK 2.14, the
//! `sl_*.h` headers of the SDK's `include` folder), written down by hand from
//! those headers: structures that begin with a chained header (next, type id,
//! version), the features, buffer types and options used here, and the
//! signatures of the exported and per-feature functions. No NVIDIA header or
//! binary is part of this repository; the library is loaded at run time
//! (`super::load`). The offsets the SDK asserts in `sl.api/sl.cpp` are asserted
//! again in the tests below.
#![allow(dead_code)]

use std::ffi::{c_char, c_void};

/// A structure type id (a GUID).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StructType {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> StructType {
    StructType { data1, data2, data3, data4 }
}

/// The header every chained structure starts with.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct BaseStructure {
    pub next: *mut BaseStructure,
    pub kind: StructType,
    pub version: usize,
}

impl BaseStructure {
    pub const fn new(kind: StructType, version: usize) -> Self {
        BaseStructure { next: std::ptr::null_mut(), kind, version }
    }
}

pub const PREFERENCES: StructType = guid(0x1ca1_0965, 0xbf8e, 0x432b, [0x8d, 0xa1, 0x67, 0x16, 0xd8, 0x79, 0xfb, 0x14]);
pub const RESOURCE: StructType = guid(0x3a9d_70cf, 0x2418, 0x4b72, [0x83, 0x91, 0x13, 0xf8, 0x72, 0x1c, 0x72, 0x61]);
pub const RESOURCE_TAG: StructType = guid(0x4c6a_5aad, 0xb445, 0x496c, [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53]);
pub const CONSTANTS: StructType = guid(0xdcd3_5ad7, 0x4e4a, 0x4bad, [0xa9, 0x0c, 0xe0, 0xc4, 0x9e, 0xb2, 0x3a, 0xfe]);
pub const VIEWPORT_HANDLE: StructType = guid(0x171b_6435, 0x9b3c, 0x4fc8, [0x99, 0x94, 0xfb, 0xe5, 0x25, 0x69, 0xaa, 0xa4]);
pub const FEATURE_VERSION: StructType = guid(0x6d5b_51f0, 0x076b, 0x486d, [0x99, 0x95, 0x5a, 0x56, 0x10, 0x43, 0xf5, 0xc1]);
pub const ADAPTER_INFO: StructType = guid(0x0677_315f, 0xa746, 0x4492, [0x9f, 0x42, 0xcb, 0x61, 0x42, 0xc9, 0xc3, 0xd4]);
pub const FEATURE_REQUIREMENTS: StructType =
    guid(0x6671_4097, 0xac6d, 0x4bc6, [0x89, 0x15, 0x1e, 0x0f, 0x55, 0xa6, 0xb6, 0x1f]);
pub const DLSS_OPTIONS: StructType = guid(0x6ac8_26e4, 0x4c61, 0x4101, [0xa9, 0x2d, 0x63, 0x8d, 0x42, 0x10, 0x57, 0xb8]);
pub const DLSS_OPTIMAL_SETTINGS: StructType =
    guid(0xef1d_0957, 0xfd58, 0x4df7, [0xb5, 0x04, 0x8b, 0x69, 0xd8, 0xaa, 0x6b, 0x76]);
pub const DLSSD_OPTIONS: StructType =
    guid(0x0ad8_7504, 0x774e, 0x4bf3, [0x96, 0x33, 0xa4, 0x4d, 0x1f, 0x7f, 0x9c, 0xb8]);
pub const DLSSD_OPTIMAL_SETTINGS: StructType =
    guid(0xfbd0_c637, 0xa28f, 0x41f2, [0xbc, 0x91, 0xb4, 0x21, 0xfa, 0xee, 0x8e, 0x1e]);
pub const DLSSD_STATE: StructType =
    guid(0x7187_3c14, 0xf8ca, 0x4767, [0x9e, 0xaf, 0x3b, 0x43, 0x93, 0xea, 0x98, 0xfa]);
pub const DLSSG_OPTIONS: StructType = guid(0xfac5_f1cb, 0x2dfd, 0x4f36, [0xa1, 0xe6, 0x3a, 0x9e, 0x86, 0x52, 0x56, 0xc5]);
pub const DLSSG_STATE: StructType = guid(0xcc8a_c8e1, 0xa179, 0x44f5, [0x97, 0xfa, 0xe7, 0x41, 0x12, 0xf9, 0xbc, 0x61]);
pub const REFLEX_OPTIONS: StructType = guid(0xf03a_f81a, 0x6d0b, 0x4902, [0xa6, 0x51, 0xc4, 0x96, 0x5e, 0x21, 0x54, 0x34]);

/// `sl::kSDKVersion` of the headers mirrored here (2.14.16).
pub const SDK_VERSION: u64 = (2 << 48) | (14 << 32) | (16 << 16) | 0xfedc;

// Features (`sl::Feature`).
pub const FEATURE_DLSS: u32 = 0;
pub const FEATURE_REFLEX: u32 = 3;
pub const FEATURE_PCL: u32 = 4;
pub const FEATURE_DLSS_G: u32 = 1000;
/// `sl::kFeatureDLSS_RR`: DLSS Ray Reconstruction, served by the `sl.dlss_d.dll`
/// plugin. It is an extension of DLSS (0): a reconstruction evaluation replaces
/// that viewport's SR evaluation rather than following it, which is why the
/// caller never asks for both in one frame.
pub const FEATURE_DLSS_RR: u32 = 1001;

// Buffer types (`sl::BufferType`).
pub const BUFFER_DEPTH: u32 = 0;
pub const BUFFER_MOTION_VECTORS: u32 = 1;
pub const BUFFER_HUDLESS_COLOR: u32 = 2;
pub const BUFFER_SCALING_INPUT_COLOR: u32 = 3;
pub const BUFFER_SCALING_OUTPUT_COLOR: u32 = 4;
/// Guide buffers Ray Reconstruction reads. It wants albedo, specular albedo and
/// normal-roughness; `NORMALS` + `ROUGHNESS` are the unpacked spelling of the
/// last one, and `SPECULAR_MOTION_VECTORS`, `SPECULAR_HIT_DISTANCE` and
/// `LINEAR_DEPTH` are optional refinements this layer does not feed.
pub const BUFFER_NORMALS: u32 = 5;
pub const BUFFER_ROUGHNESS: u32 = 6;
pub const BUFFER_ALBEDO: u32 = 7;
pub const BUFFER_SPECULAR_ALBEDO: u32 = 8;
pub const BUFFER_SPECULAR_MOTION_VECTORS: u32 = 10;
pub const BUFFER_EXPOSURE: u32 = 13;
pub const BUFFER_NORMAL_ROUGHNESS: u32 = 14;
pub const BUFFER_UI_COLOR_AND_ALPHA: u32 = 23;
pub const BUFFER_BIAS_CURRENT_COLOR_HINT: u32 = 29;
pub const BUFFER_SPECULAR_HIT_DISTANCE: u32 = 42;
pub const BUFFER_LINEAR_DEPTH: u32 = 49;

// `sl::ResourceType` (a char).
pub const RESOURCE_TEX2D: u8 = 0;

// `sl::ResourceLifecycle`.
pub const ONLY_VALID_NOW: u32 = 0;
pub const VALID_UNTIL_PRESENT: u32 = 1;
pub const VALID_UNTIL_EVALUATE: u32 = 2;

// `sl::Boolean` (a char).
pub const FALSE: u8 = 0;
pub const TRUE: u8 = 1;
pub const INVALID: u8 = 2;

pub const fn boolean(value: bool) -> u8 {
    if value { TRUE } else { FALSE }
}

/// `sl::INVALID_FLOAT`: a value left unset.
pub const INVALID_FLOAT: f32 = f32::MAX;

// `sl::PreferenceFlags`.
pub const DISABLE_CL_STATE_TRACKING: u64 = 1 << 0;
pub const DISABLE_DEBUG_TEXT: u64 = 1 << 1;
pub const USE_MANUAL_HOOKING: u64 = 1 << 2;
pub const USE_DXGI_FACTORY_PROXY: u64 = 1 << 5;
pub const USE_FRAME_BASED_RESOURCE_TAGGING: u64 = 1 << 7;

// `sl::LogLevel`, `sl::LogType`.
pub const LOG_DEFAULT: u32 = 1;
pub const LOG_VERBOSE: u32 = 2;
pub const LOG_INFO: u32 = 0;
pub const LOG_WARN: u32 = 1;
pub const LOG_ERROR: u32 = 2;

// `sl::RenderAPI`, `sl::EngineType`.
pub const RENDER_API_D3D12: u32 = 1;
pub const ENGINE_CUSTOM: u32 = 0;

// `sl::DLSSMode`.
pub const DLSS_OFF: u32 = 0;
pub const DLSS_MAX_PERFORMANCE: u32 = 1;
pub const DLSS_BALANCED: u32 = 2;
pub const DLSS_MAX_QUALITY: u32 = 3;
pub const DLSS_ULTRA_PERFORMANCE: u32 = 4;
pub const DLSS_ULTRA_QUALITY: u32 = 5;
pub const DLSS_DLAA: u32 = 6;

// `sl::DLSSDPreset` (`sl_dlss_d.h`): the transformer presets the header still
// recommends. `ePresetG` (7) onwards "reverts to default", so they are not
// offered.
pub const DLSSD_PRESET_DEFAULT: u32 = 0;
pub const DLSSD_PRESET_D: u32 = 4;
pub const DLSSD_PRESET_E: u32 = 5;
pub const DLSSD_PRESET_F: u32 = 6;

// `sl::DLSSDNormalRoughnessMode`: unpacked wants `BUFFER_NORMALS` and
// `BUFFER_ROUGHNESS` separately; packed wants both in `BUFFER_NORMAL_ROUGHNESS`
// with roughness in the alpha channel.
pub const NORMAL_ROUGHNESS_UNPACKED: u32 = 0;
pub const NORMAL_ROUGHNESS_PACKED: u32 = 1;

// `sl::DLSSGMode`, `sl::DLSSGFlags`.
pub const DLSSG_OFF: u32 = 0;
pub const DLSSG_ON: u32 = 1;
/// `DLSSGFlags::eRequestVRAMEstimate`: fills
/// `DlssgState::estimated_vram_usage_in_bytes`. Expensive, so asked once and
/// then cleared.
pub const DLSSG_REQUEST_VRAM_ESTIMATE: u32 = 1 << 2;
pub const DLSSG_RETAIN_RESOURCES_WHEN_OFF: u32 = 1 << 3;

// `sl::ReflexMode`.
pub const REFLEX_OFF: u32 = 0;
pub const REFLEX_LOW_LATENCY: u32 = 1;
pub const REFLEX_LOW_LATENCY_WITH_BOOST: u32 = 2;

// `sl::PCLMarker`.
pub const SIMULATION_START: u32 = 0;
pub const SIMULATION_END: u32 = 1;
pub const RENDER_SUBMIT_START: u32 = 2;
pub const RENDER_SUBMIT_END: u32 = 3;
pub const PRESENT_START: u32 = 4;
pub const PRESENT_END: u32 = 5;
/// `sl::PCLMarker::eTriggerFlash`: the flash indicator was triggered.
pub const TRIGGER_FLASH: u32 = 7;
/// `sl::PCLMarker::eControllerInputSample`. `eInputSample` (6) is commented
/// out of the 2.14.16 header as deprecated; 13 is the live input marker.
pub const CONTROLLER_INPUT_SAMPLE: u32 = 13;

/// `sl::Preferences` (version 1).
#[repr(C)]
pub struct Preferences {
    pub base: BaseStructure,
    pub show_console: bool,
    pub log_level: u32,
    pub paths_to_plugins: *const *const u16,
    pub num_paths_to_plugins: u32,
    pub path_to_logs_and_data: *const u16,
    pub allocate_callback: *const c_void,
    pub release_callback: *const c_void,
    pub log_message_callback: Option<LogCallback>,
    pub flags: u64,
    pub features_to_load: *const u32,
    pub num_features_to_load: u32,
    pub application_id: u32,
    pub engine: u32,
    pub engine_version: *const c_char,
    pub project_id: *const c_char,
    pub render_api: u32,
}

pub type LogCallback = unsafe extern "C" fn(kind: u32, message: *const c_char);

/// `sl::Resource` (version 1): for D3D12 the resource and its state are what
/// counts.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Resource {
    pub base: BaseStructure,
    pub kind: u8,
    pub native: *mut c_void,
    pub memory: *mut c_void,
    pub view: *mut c_void,
    pub state: u32,
    pub width: u32,
    pub height: u32,
    pub native_format: u32,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub gpu_virtual_address: u64,
    pub flags: u32,
    pub usage: u32,
    pub internal_flags: u16,
    pub reserved: u16,
}

impl Resource {
    /// A 2D texture in host state `state`.
    pub fn texture(native: *mut c_void, state: u32) -> Self {
        Resource {
            base: BaseStructure::new(RESOURCE, 1),
            kind: RESOURCE_TEX2D,
            native,
            memory: std::ptr::null_mut(),
            view: std::ptr::null_mut(),
            state,
            width: 0,
            height: 0,
            native_format: 0,
            mip_levels: 0,
            array_layers: 0,
            gpu_virtual_address: 0,
            flags: 0,
            usage: 0,
            internal_flags: 0,
            reserved: 0,
        }
    }
}

/// `sl::Extent`: the area of a resource that counts (all of it if empty).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extent {
    pub top: u32,
    pub left: u32,
    pub width: u32,
    pub height: u32,
}

impl Extent {
    /// The top left `size` of a resource.
    pub const fn sized(size: [u32; 2]) -> Self {
        Extent { top: 0, left: 0, width: size[0], height: size[1] }
    }
}

/// `sl::ResourceTag` (version 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ResourceTag {
    pub base: BaseStructure,
    pub resource: *mut Resource,
    pub kind: u32,
    pub lifecycle: u32,
    pub extent: Extent,
}

impl ResourceTag {
    pub fn new(resource: *mut Resource, kind: u32, lifecycle: u32, extent: Extent) -> Self {
        ResourceTag { base: BaseStructure::new(RESOURCE_TAG, 1), resource, kind, lifecycle, extent }
    }
}

/// `sl::float4x4`: four rows.
pub type Float4x4 = [[f32; 4]; 4];

/// `sl::Constants` (version 2): per frame and viewport.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Constants {
    pub base: BaseStructure,
    pub camera_view_to_clip: Float4x4,
    pub clip_to_camera_view: Float4x4,
    pub clip_to_lens_clip: Float4x4,
    pub clip_to_prev_clip: Float4x4,
    pub prev_clip_to_clip: Float4x4,
    pub jitter_offset: [f32; 2],
    pub mvec_scale: [f32; 2],
    pub camera_pinhole_offset: [f32; 2],
    pub camera_pos: [f32; 3],
    pub camera_up: [f32; 3],
    pub camera_right: [f32; 3],
    pub camera_fwd: [f32; 3],
    pub camera_near: f32,
    pub camera_far: f32,
    pub camera_fov: f32,
    pub camera_aspect_ratio: f32,
    pub motion_vectors_invalid_value: f32,
    pub depth_inverted: u8,
    pub camera_motion_included: u8,
    pub motion_vectors_3d: u8,
    pub reset: u8,
    pub orthographic_projection: u8,
    pub motion_vectors_dilated: u8,
    pub motion_vectors_jittered: u8,
    pub min_relative_linear_depth_object_separation: f32,
}

/// `sl::ViewportHandle`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ViewportHandle {
    pub base: BaseStructure,
    pub value: u32,
}

impl ViewportHandle {
    pub const fn new(value: u32) -> Self {
        ViewportHandle { base: BaseStructure::new(VIEWPORT_HANDLE, 1), value }
    }
}

/// `sl::Version`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.build)
    }
}

/// `sl::FeatureVersion`.
#[repr(C)]
pub struct FeatureVersion {
    pub base: BaseStructure,
    pub version_sl: Version,
    pub version_ngx: Version,
}

/// `sl::AdapterInfo`.
#[repr(C)]
pub struct AdapterInfo {
    pub base: BaseStructure,
    pub device_luid: *const u8,
    pub device_luid_size: u32,
    pub vk_physical_device: *mut c_void,
}

/// `sl::FeatureRequirements` (version 2).
#[repr(C)]
pub struct FeatureRequirements {
    pub base: BaseStructure,
    pub flags: u32,
    pub max_num_cpu_threads: u32,
    pub max_num_viewports: u32,
    pub num_required_tags: u32,
    pub required_tags: *const u32,
    pub os_version_detected: Version,
    pub os_version_required: Version,
    pub driver_version_detected: Version,
    pub driver_version_required: Version,
    pub vk_num_compute_queues_required: u32,
    pub vk_num_graphics_queues_required: u32,
    pub vk_num_device_extensions: u32,
    pub vk_device_extensions: *const *const c_char,
    pub vk_num_instance_extensions: u32,
    pub vk_instance_extensions: *const *const c_char,
    pub vk_num_features12: u32,
    pub vk_features12: *const *const c_char,
    pub vk_num_features13: u32,
    pub vk_features13: *const *const c_char,
    pub vk_num_optical_flow_queues_required: u32,
}

/// `sl::FeatureRequirementFlags`.
pub const REQUIRES_D3D12: u32 = 1 << 1;
pub const REQUIRES_VSYNC_OFF: u32 = 1 << 3;
pub const REQUIRES_HARDWARE_SCHEDULING: u32 = 1 << 4;

/// `sl::DLSSOptions` (version 3).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DlssOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub sharpness: f32,
    pub pre_exposure: f32,
    pub exposure_scale: f32,
    pub color_buffers_hdr: u8,
    pub indicator_invert_axis_x: u8,
    pub indicator_invert_axis_y: u8,
    pub dlaa_preset: u32,
    pub quality_preset: u32,
    pub balanced_preset: u32,
    pub performance_preset: u32,
    pub ultra_performance_preset: u32,
    pub ultra_quality_preset: u32,
    pub use_auto_exposure: u8,
    pub alpha_upscaling_enabled: u8,
}

impl DlssOptions {
    /// The header's defaults, with `mode` for an output of `output`.
    pub fn new(mode: u32, output: [u32; 2], preset: u32) -> Self {
        DlssOptions {
            base: BaseStructure::new(DLSS_OPTIONS, 3),
            mode,
            output_width: output[0],
            output_height: output[1],
            sharpness: 0.0,
            pre_exposure: 1.0,
            exposure_scale: 1.0,
            color_buffers_hdr: TRUE,
            indicator_invert_axis_x: FALSE,
            indicator_invert_axis_y: FALSE,
            dlaa_preset: preset,
            quality_preset: preset,
            balanced_preset: preset,
            performance_preset: preset,
            ultra_performance_preset: preset,
            ultra_quality_preset: preset,
            use_auto_exposure: FALSE,
            alpha_upscaling_enabled: FALSE,
        }
    }
}

/// `sl::DLSSOptimalSettings`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DlssOptimalSettings {
    pub base: BaseStructure,
    pub optimal_render_width: u32,
    pub optimal_render_height: u32,
    pub optimal_sharpness: f32,
    pub render_width_min: u32,
    pub render_height_min: u32,
    pub render_width_max: u32,
    pub render_height_max: u32,
}

impl Default for DlssOptimalSettings {
    fn default() -> Self {
        DlssOptimalSettings {
            base: BaseStructure::new(DLSS_OPTIMAL_SETTINGS, 1),
            optimal_render_width: 0,
            optimal_render_height: 0,
            optimal_sharpness: 0.0,
            render_width_min: 0,
            render_height_min: 0,
            render_width_max: 0,
            render_height_max: 0,
        }
    }
}

/// The identity `sl::float4x4`, for the matrices of a `DlssdOptions` the caller
/// fills in afterwards.
pub const IDENTITY4: Float4x4 =
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// `sl::DLSSDOptions` (version 3): the DLSS options plus Ray Reconstruction's
/// normal-roughness mode and the two matrices from world space to camera view
/// space and back (`cameraViewToWorld = worldToCameraView.inverse()`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DlssdOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub sharpness: f32,
    pub pre_exposure: f32,
    pub exposure_scale: f32,
    pub color_buffers_hdr: u8,
    pub indicator_invert_axis_x: u8,
    pub indicator_invert_axis_y: u8,
    pub normal_roughness_mode: u32,
    pub world_to_camera_view: Float4x4,
    pub camera_view_to_world: Float4x4,
    pub alpha_upscaling_enabled: u8,
    pub dlaa_preset: u32,
    pub quality_preset: u32,
    pub balanced_preset: u32,
    pub performance_preset: u32,
    pub ultra_performance_preset: u32,
    pub ultra_quality_preset: u32,
}

impl DlssdOptions {
    /// The header's defaults, with `mode` for an output of `output` and
    /// `preset` for every quality preset. `normal_roughness_mode` is packed
    /// because that is the one layout this layer can decode to.
    pub fn new(mode: u32, output: [u32; 2], preset: u32) -> Self {
        DlssdOptions {
            base: BaseStructure::new(DLSSD_OPTIONS, 3),
            mode,
            output_width: output[0],
            output_height: output[1],
            sharpness: 0.0,
            pre_exposure: 1.0,
            exposure_scale: 1.0,
            color_buffers_hdr: TRUE,
            indicator_invert_axis_x: FALSE,
            indicator_invert_axis_y: FALSE,
            normal_roughness_mode: NORMAL_ROUGHNESS_PACKED,
            world_to_camera_view: IDENTITY4,
            camera_view_to_world: IDENTITY4,
            alpha_upscaling_enabled: FALSE,
            dlaa_preset: preset,
            quality_preset: preset,
            balanced_preset: preset,
            performance_preset: preset,
            ultra_performance_preset: preset,
            ultra_quality_preset: preset,
        }
    }
}

/// `sl::DLSSDOptimalSettings`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DlssdOptimalSettings {
    pub base: BaseStructure,
    pub optimal_render_width: u32,
    pub optimal_render_height: u32,
    pub optimal_sharpness: f32,
    pub render_width_min: u32,
    pub render_height_min: u32,
    pub render_width_max: u32,
    pub render_height_max: u32,
}

impl Default for DlssdOptimalSettings {
    fn default() -> Self {
        DlssdOptimalSettings {
            base: BaseStructure::new(DLSSD_OPTIMAL_SETTINGS, 1),
            optimal_render_width: 0,
            optimal_render_height: 0,
            optimal_sharpness: 0.0,
            render_width_min: 0,
            render_height_min: 0,
            render_width_max: 0,
            render_height_max: 0,
        }
    }
}

/// `sl::DLSSDState`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DlssdState {
    pub base: BaseStructure,
    pub estimated_vram_usage_in_bytes: u64,
}

impl Default for DlssdState {
    fn default() -> Self {
        DlssdState { base: BaseStructure::new(DLSSD_STATE, 1), estimated_vram_usage_in_bytes: 0 }
    }
}

/// `sl::DLSSGOptions` (version 5).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DlssgOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub num_frames_to_generate: u32,
    pub flags: u32,
    pub dynamic_res_width: u32,
    pub dynamic_res_height: u32,
    pub num_back_buffers: u32,
    pub mvec_depth_width: u32,
    pub mvec_depth_height: u32,
    pub color_width: u32,
    pub color_height: u32,
    pub color_buffer_format: u32,
    pub mvec_buffer_format: u32,
    pub depth_buffer_format: u32,
    pub hud_less_buffer_format: u32,
    pub ui_buffer_format: u32,
    pub on_error_callback: Option<ApiErrorCallback>,
    pub reserved15: u8,
    pub queue_parallelism_mode: u32,
    pub enable_user_interface_recomposition: u8,
    pub dynamic_target_frame_rate: f32,
}

/// `PFunOnAPIErrorCallback`: the HRESULT a present returned (a union of
/// HRESULT and VkResult, passed by reference).
pub type ApiErrorCallback = unsafe extern "C" fn(error: *const i32);

impl DlssgOptions {
    pub fn new(mode: u32) -> Self {
        DlssgOptions {
            base: BaseStructure::new(DLSSG_OPTIONS, 5),
            mode,
            num_frames_to_generate: 1,
            flags: 0,
            dynamic_res_width: 0,
            dynamic_res_height: 0,
            num_back_buffers: 0,
            mvec_depth_width: 0,
            mvec_depth_height: 0,
            color_width: 0,
            color_height: 0,
            color_buffer_format: 0,
            mvec_buffer_format: 0,
            depth_buffer_format: 0,
            hud_less_buffer_format: 0,
            ui_buffer_format: 0,
            on_error_callback: None,
            reserved15: INVALID,
            queue_parallelism_mode: 0,
            enable_user_interface_recomposition: FALSE,
            dynamic_target_frame_rate: 0.0,
        }
    }
}

/// `sl::DLSSGState` (version 4).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DlssgState {
    pub base: BaseStructure,
    pub estimated_vram_usage_in_bytes: u64,
    pub status: u32,
    pub min_width_or_height: u32,
    pub num_frames_actually_presented: u32,
    pub num_frames_to_generate_max: u32,
    pub reserved4: u8,
    pub is_vsync_support_available: u8,
    pub inputs_processing_completion_fence: *mut c_void,
    pub last_present_inputs_processing_completion_fence_value: u64,
    pub is_dynamic_mfg_supported: u8,
}

impl Default for DlssgState {
    fn default() -> Self {
        DlssgState {
            base: BaseStructure::new(DLSSG_STATE, 4),
            estimated_vram_usage_in_bytes: 0,
            status: 0,
            min_width_or_height: 0,
            num_frames_actually_presented: 0,
            num_frames_to_generate_max: 0,
            reserved4: 0,
            is_vsync_support_available: 0,
            inputs_processing_completion_fence: std::ptr::null_mut(),
            last_present_inputs_processing_completion_fence_value: 0,
            is_dynamic_mfg_supported: 0,
        }
    }
}

/// `sl::ReflexOptions`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ReflexOptions {
    pub base: BaseStructure,
    pub mode: u32,
    pub frame_limit_us: u32,
    pub use_markers_to_optimize: bool,
    pub virtual_key: u16,
    pub id_thread: u32,
}

/// An opaque `sl::FrameToken` (a structure with a virtual table).
pub type FrameToken = c_void;

// The exported functions (`sl_core_api.h`): C++ references are pointers;
// `sl::Result` is an `int`.
pub type SlInit = unsafe extern "C" fn(*const Preferences, u64) -> i32;
pub type SlShutdown = unsafe extern "C" fn() -> i32;
pub type SlIsFeatureSupported = unsafe extern "C" fn(u32, *const AdapterInfo) -> i32;
pub type SlSetFeatureLoaded = unsafe extern "C" fn(u32, bool) -> i32;
pub type SlEvaluateFeature =
    unsafe extern "C" fn(u32, *const FrameToken, *const *const BaseStructure, u32, *mut c_void) -> i32;
pub type SlFreeResources = unsafe extern "C" fn(u32, *const ViewportHandle) -> i32;
pub type SlSetTagForFrame =
    unsafe extern "C" fn(*const FrameToken, *const ViewportHandle, *const ResourceTag, u32, *mut c_void) -> i32;
pub type SlGetFeatureRequirements = unsafe extern "C" fn(u32, *mut FeatureRequirements) -> i32;
pub type SlGetFeatureVersion = unsafe extern "C" fn(u32, *mut FeatureVersion) -> i32;
pub type SlUpgradeInterface = unsafe extern "C" fn(*mut *mut c_void) -> i32;
pub type SlSetConstants = unsafe extern "C" fn(*const Constants, *const FrameToken, *const ViewportHandle) -> i32;
pub type SlGetNativeInterface = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;
pub type SlGetFeatureFunction = unsafe extern "C" fn(u32, *const c_char, *mut *mut c_void) -> i32;
pub type SlGetNewFrameToken = unsafe extern "C" fn(*mut *mut FrameToken, *const u32) -> i32;
pub type SlSetD3DDevice = unsafe extern "C" fn(*mut c_void) -> i32;

// Per-feature functions (`slGetFeatureFunction`).
pub type SlDlssGetOptimalSettings = unsafe extern "C" fn(*const DlssOptions, *mut DlssOptimalSettings) -> i32;
pub type SlDlssSetOptions = unsafe extern "C" fn(*const ViewportHandle, *const DlssOptions) -> i32;
pub type SlDlssdGetOptimalSettings =
    unsafe extern "C" fn(*const DlssdOptions, *mut DlssdOptimalSettings) -> i32;
pub type SlDlssdGetState = unsafe extern "C" fn(*const ViewportHandle, *mut DlssdState) -> i32;
pub type SlDlssdSetOptions = unsafe extern "C" fn(*const ViewportHandle, *const DlssdOptions) -> i32;
pub type SlDlssgSetOptions = unsafe extern "C" fn(*const ViewportHandle, *const DlssgOptions) -> i32;
pub type SlDlssgGetState = unsafe extern "C" fn(*const ViewportHandle, *mut DlssgState, *const DlssgOptions) -> i32;
pub type SlReflexSetOptions = unsafe extern "C" fn(*const ReflexOptions) -> i32;
/// `PFun_slReflexSleep`: Reflex's pacing sleep for the frame about to render.
pub type SlReflexSleep = unsafe extern "C" fn(*const FrameToken) -> i32;
pub type SlPclSetMarker = unsafe extern "C" fn(u32, *const FrameToken) -> i32;

// `sl::Result` codes inspected explicitly (`result_name` lists all 40).
pub const RESULT_OK: i32 = 0;
pub const RESULT_DRIVER_OUT_OF_DATE: i32 = 2;
pub const RESULT_OS_OUT_OF_DATE: i32 = 3;
pub const RESULT_OS_DISABLED_HWS: i32 = 4;
pub const RESULT_NO_SUPPORTED_ADAPTER_FOUND: i32 = 6;
pub const RESULT_ADAPTER_NOT_SUPPORTED: i32 = 7;
pub const RESULT_FEATURE_NOT_SUPPORTED: i32 = 32;
pub const RESULT_WARN_OUT_OF_VRAM: i32 = 39;

/// The name of an `sl::Result`, for the log.
pub fn result_name(code: i32) -> &'static str {
    const NAMES: [&str; 40] = [
        "ok",
        "IO error",
        "driver out of date",
        "OS out of date",
        "OS hardware scheduling disabled",
        "device not created",
        "no supported adapter found",
        "adapter not supported",
        "no plugins",
        "Vulkan API",
        "DXGI API",
        "D3D API",
        "NRD API",
        "NVAPI",
        "Reflex API",
        "NGX failed",
        "JSON parsing",
        "missing proxy",
        "missing resource state",
        "invalid integration",
        "missing input parameter",
        "not initialized",
        "compute failed",
        "init not called",
        "exception handler",
        "invalid parameter",
        "missing constants",
        "duplicated constants",
        "missing or invalid API",
        "common constants missing",
        "unsupported interface",
        "feature missing",
        "feature not supported",
        "feature missing hooks",
        "feature failed to load",
        "feature wrong priority",
        "feature missing dependency",
        "feature manager invalid state",
        "invalid state",
        "warning: out of VRAM",
    ];
    usize::try_from(code).ok().and_then(|i| NAMES.get(i)).copied().unwrap_or("unknown result")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// The offsets `sl.api/sl.cpp` asserts (they may only grow at the end).
    #[test]
    fn offsets_match_the_sdk_asserts() {
        assert_eq!(size_of::<BaseStructure>(), 32);
        assert_eq!(offset_of!(Preferences, render_api), 136);
        assert_eq!(offset_of!(ResourceTag, extent), 48);
        assert_eq!(offset_of!(Resource, internal_flags), 104);
        assert_eq!(offset_of!(Resource, reserved), 106);
        assert_eq!(offset_of!(Constants, motion_vectors_jittered), 450);
        assert_eq!(offset_of!(FeatureVersion, version_ngx), 44);
        assert_eq!(offset_of!(FeatureRequirements, vk_num_optical_flow_queues_required), 176);
        assert_eq!(offset_of!(AdapterInfo, vk_physical_device), 48);
    }

    /// Fields the SDK does not assert, laid out as the headers' C++ would.
    #[test]
    fn feature_structures_lay_out_as_the_headers() {
        assert_eq!(offset_of!(Constants, jitter_offset), 352);
        assert_eq!(offset_of!(Constants, camera_near), 424);
        assert_eq!(offset_of!(Constants, depth_inverted), 444);
        assert_eq!(offset_of!(Constants, min_relative_linear_depth_object_separation), 452);
        assert_eq!(size_of::<Constants>(), 456);
        assert_eq!(size_of::<ViewportHandle>(), 40);
        assert_eq!(offset_of!(DlssOptions, color_buffers_hdr), 56);
        assert_eq!(offset_of!(DlssOptions, dlaa_preset), 60);
        assert_eq!(offset_of!(DlssOptions, use_auto_exposure), 84);
        assert_eq!(size_of::<DlssOptions>(), 88);
        assert_eq!(offset_of!(DlssOptimalSettings, render_height_max), 56);
        assert_eq!(offset_of!(DlssdOptions, color_buffers_hdr), 56);
        assert_eq!(offset_of!(DlssdOptions, normal_roughness_mode), 60);
        assert_eq!(offset_of!(DlssdOptions, world_to_camera_view), 64);
        assert_eq!(offset_of!(DlssdOptions, camera_view_to_world), 128);
        assert_eq!(offset_of!(DlssdOptions, alpha_upscaling_enabled), 192);
        assert_eq!(offset_of!(DlssdOptions, dlaa_preset), 196);
        assert_eq!(offset_of!(DlssdOptions, ultra_quality_preset), 216);
        assert_eq!(size_of::<DlssdOptions>(), 224);
        assert_eq!(offset_of!(DlssdOptimalSettings, render_height_max), 56);
        assert_eq!(size_of::<DlssdOptimalSettings>(), 64);
        assert_eq!(offset_of!(DlssdState, estimated_vram_usage_in_bytes), 32);
        assert_eq!(size_of::<DlssdState>(), 40);
        assert_eq!(offset_of!(DlssgOptions, on_error_callback), 96);
        assert_eq!(offset_of!(DlssgOptions, queue_parallelism_mode), 108);
        assert_eq!(offset_of!(DlssgOptions, dynamic_target_frame_rate), 116);
        assert_eq!(size_of::<DlssgOptions>(), 120);
        assert_eq!(offset_of!(DlssgState, num_frames_actually_presented), 48);
        assert_eq!(offset_of!(DlssgState, inputs_processing_completion_fence), 64);
        assert_eq!(offset_of!(DlssgState, is_dynamic_mfg_supported), 80);
        assert_eq!(offset_of!(ReflexOptions, virtual_key), 42);
        assert_eq!(size_of::<ReflexOptions>(), 48);
        assert_eq!(size_of::<Resource>(), 112);
        assert_eq!(size_of::<ResourceTag>(), 64);
    }

    /// The values the 2.14.16 headers give (sl_dlss_g.h, sl_pcl.h,
    /// sl_core_types.h: `kFeatureDLSS_G`).
    #[test]
    fn frame_generation_and_pcl_constants_match_the_headers() {
        assert_eq!(DLSSG_REQUEST_VRAM_ESTIMATE, 1 << 2);
        assert_eq!(DLSSG_RETAIN_RESOURCES_WHEN_OFF, 1 << 3);
        assert_eq!(TRIGGER_FLASH, 7);
        assert_eq!(CONTROLLER_INPUT_SAMPLE, 13);
        assert_eq!(REFLEX_OFF, 0);
        assert_eq!(FEATURE_REFLEX, 3);
        assert_eq!(FEATURE_DLSS_G, 1000);
    }

    /// The values the 2.14.16 headers give (`sl_core_types.h` for the feature
    /// and buffer types, `sl_dlss_d.h` for the presets and modes).
    #[test]
    fn ray_reconstruction_constants_match_the_headers() {
        assert_eq!(FEATURE_DLSS_RR, 1001);
        assert_eq!(BUFFER_NORMALS, 5);
        assert_eq!(BUFFER_ROUGHNESS, 6);
        assert_eq!(BUFFER_ALBEDO, 7);
        assert_eq!(BUFFER_SPECULAR_ALBEDO, 8);
        assert_eq!(BUFFER_SPECULAR_MOTION_VECTORS, 10);
        assert_eq!(BUFFER_NORMAL_ROUGHNESS, 14);
        assert_eq!(BUFFER_SPECULAR_HIT_DISTANCE, 42);
        assert_eq!(BUFFER_LINEAR_DEPTH, 49);
        assert_eq!(DLSSD_PRESET_DEFAULT, 0);
        assert_eq!(DLSSD_PRESET_D, 4);
        assert_eq!(DLSSD_PRESET_E, 5);
        assert_eq!(DLSSD_PRESET_F, 6);
        assert_eq!(NORMAL_ROUGHNESS_UNPACKED, 0);
        assert_eq!(NORMAL_ROUGHNESS_PACKED, 1);
    }

    /// The options structure is the version the header declares (`kStructVersion3`,
    /// or the plugin refuses it) and starts from the header's defaults.
    #[test]
    fn the_ray_reconstruction_options_start_from_the_header_defaults() {
        let options = DlssdOptions::new(DLSS_DLAA, [2560, 1440], DLSSD_PRESET_F);
        assert_eq!(options.base.kind, DLSSD_OPTIONS);
        assert_eq!(options.base.version, 3);
        assert_eq!(options.mode, DLSS_DLAA);
        assert_eq!(options.output_width, 2560);
        assert_eq!(options.output_height, 1440);
        assert_eq!(options.color_buffers_hdr, TRUE);
        assert_eq!(options.normal_roughness_mode, NORMAL_ROUGHNESS_PACKED);
        assert_eq!(options.world_to_camera_view, IDENTITY4);
        assert_eq!(options.ultra_quality_preset, DLSSD_PRESET_F);
        assert_eq!(DlssdOptimalSettings::default().base.kind, DLSSD_OPTIMAL_SETTINGS);
        assert_eq!(DlssdOptimalSettings::default().base.version, 1);
        assert_eq!(DlssdState::default().base.kind, DLSSD_STATE);
    }

    #[test]
    fn the_sdk_version_is_2_14_16() {
        assert_eq!(SDK_VERSION >> 48, 2);
        assert_eq!((SDK_VERSION >> 32) & 0xffff, 14);
        assert_eq!((SDK_VERSION >> 16) & 0xffff, 16);
        assert_eq!(SDK_VERSION & 0xffff, 0xfedc);
        assert_eq!(result_name(RESULT_OK), "ok");
        assert_eq!(result_name(RESULT_DRIVER_OUT_OF_DATE), "driver out of date");
        assert_eq!(result_name(RESULT_OS_OUT_OF_DATE), "OS out of date");
        assert_eq!(result_name(RESULT_OS_DISABLED_HWS), "OS hardware scheduling disabled");
        assert_eq!(result_name(RESULT_NO_SUPPORTED_ADAPTER_FOUND), "no supported adapter found");
        assert_eq!(result_name(RESULT_ADAPTER_NOT_SUPPORTED), "adapter not supported");
        assert_eq!(result_name(26), "missing constants");
        assert_eq!(result_name(RESULT_FEATURE_NOT_SUPPORTED), "feature not supported");
        assert_eq!(result_name(RESULT_WARN_OUT_OF_VRAM), "warning: out of VRAM");
        assert_eq!(result_name(-1), "unknown result");
    }
}
