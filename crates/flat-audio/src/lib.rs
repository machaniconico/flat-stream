pub mod capture;
pub mod devices;
pub mod dsp;
pub mod mixer;

pub use capture::{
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
pub use mixer::{silence_meter, AudioBus, AudioError, AudioMixer, BusOutputs, MixerSource};
pub mod soundboard;
pub use soundboard::SoundboardPlayer;
