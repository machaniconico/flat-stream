pub mod capture;
pub mod denoise;
pub mod native;
#[cfg(target_os = "linux")]
mod native_linux;
#[cfg(target_os = "windows")]
mod native_win;
pub use denoise::*;
pub use native::*;
pub mod devices;
pub mod dsp;
pub mod mixer;

pub use capture::{
    GuestAudioSource, GuestAudioStats, GUEST_AUDIO_BUFFER_MS, GUEST_AUDIO_PREBUFFER_MS,
    GUEST_AUDIO_MAX_LATENCY_MS, GUEST_AUDIO_MAX_CHUNK_FRAMES, GUEST_AUDIO_MIN_RATE, GUEST_AUDIO_MAX_RATE,
    build_audio_capture_args, AudioCapture, FfmpegAudioSource, VirtualAudioKind,
    VirtualToneSource,
};
pub use devices::{
    discover_audio_targets, parse_ffmpeg_dshow_audio_devices, parse_pactl_short_sources,
    parse_pactl_sink_inputs, parse_pw_cli_nodes, AudioBackendKind, AudioCaptureTarget, AudioTargetKind,
};
pub use dsp::{
    db_to_linear, linear_to_db, peak_db, rms_db, sanitize_sample, soft_limit_sample,
    DspChain, Meter, MeterReading, SILENCE_DB,
};
mod browser;
pub use browser::{BrowserAudioConverter, BrowserBusInput};
pub use mixer::{silence_meter, AudioBus, AudioError, AudioMixer, BusOutputs, MixerSource};
pub mod soundboard;
pub use soundboard::SoundboardPlayer;
pub mod vst_host;
pub use vst_host::{AudioPluginHostOptions, AudioPluginHostStatus, AudioPluginSlotStatus,
    AudioPluginSlotState, AudioPluginFailure, AudioPluginRecovery};
pub mod vst_scan;
pub use vst_scan::{
    scan_audio_plugin_roots, standard_audio_plugin_scan_roots, AudioPluginCatalog,
    AudioPluginScanPlatform, AudioPluginScanRoot, DiscoveredAudioPlugin,
    MAX_AUDIO_PLUGIN_SCAN_DEPTH, MAX_AUDIO_PLUGIN_SCAN_ENTRIES, MAX_AUDIO_PLUGIN_SCAN_ROOTS,
    MAX_DISCOVERED_AUDIO_PLUGINS,
};

mod plugin_controls {
    #![forbid(unsafe_code)]
    pub use crate::vst_host::{AudioPluginControls, AudioPluginControlError, AudioPluginParamEdit};
    pub use flat_core::audio_plugin_protocol::{
        AudioPluginEditorMode, AudioPluginEditorState, AudioPluginParamDescriptor, AudioPluginParamSnapshot,
    };
}
#[expect(clippy::useless_attribute, reason = "keep the root re-export explicitly inside the safe boundary")]
#[forbid(unsafe_code)]
pub use plugin_controls::*;
