use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

use symphonia::core::{
    audio::{Channels, GenericAudioBufferRef, Position},
    codecs::audio::{AudioDecoder as Decoder, AudioDecoderOptions as DecoderOptions},
    errors::Error as SymphoniaError,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType, probe::Hint},
    io::MediaSourceStream,
    meta::MetadataOptions,
};
use thiserror::Error;
use yinqidao_audio_spatial::ChannelLayout;
use yinqidao_codec_avs3::{
    Av3aIsoBmffDemuxer, Avs3SpecificConfig, ChannelConfiguration, parse_dca3, probe_av3a_path,
};

use super::{
    avs3_backend::Av3aRustBackend,
    dsp::request_transport_reset,
    progressive::{self, ProgressiveMediaSource},
};

const AV3A_PCM_FRAMES_PER_CHUNK: usize = 1024;
/// Keep decoder diagnostics useful without letting an error storm grow the
/// shared stderr buffer without bound.
const AV3A_STDERR_CAPTURE_BYTES: usize = 16 * 1024;

#[derive(Debug, Error)]
pub enum DecodeError {
    /// Download is temporarily behind the playback head. Not a final EOF.
    #[error("等待网络音频缓冲")]
    Buffering,
    #[error("无法打开音频文件 {path}: {source}")]
    Open { path: PathBuf, source: io::Error },
    #[error("无法识别音频格式 {path}: {reason}")]
    Probe { path: PathBuf, reason: String },
    #[error("音频没有可解码的默认轨道: {0}")]
    MissingTrack(PathBuf),
    #[error("当前不支持音频编码 {path}: {reason}")]
    Unsupported { path: PathBuf, reason: String },
    #[error("音频解码失败 {path}: {reason}")]
    Decode { path: PathBuf, reason: String },
    #[error("音频定位失败 {path}: {reason}")]
    Seek { path: PathBuf, reason: String },
    #[error(
        "检测到 AV3A / Audio Vivid 音频，但当前 pure-Rust 路径尚不支持该 profile/layout，且没有可用的 FFmpeg fallback: {0}"
    )]
    Av3aBackend(PathBuf),
}

#[derive(Clone, Debug)]
pub struct DecodedChunk {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Clone, Debug)]
pub struct AudioFormatInfo {
    pub sample_rate: u32,
    pub total_frames: Option<u64>,
    pub container_duration: Option<Duration>,
    pub channels: u16,
}

struct SymphoniaBackend {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
}

/// Transitional fallback for AVS3 profiles/layouts that are not yet implemented by the pure-Rust
/// decoder. Basic mono prefers `Av3aRustBackend`; this process path remains for stereo/MC/HOA/LC.
struct Av3aProcessBackend {
    executable: OsString,
    path: PathBuf,
    sample_rate: u32,
    channels: u16,
    child: Child,
    stdout: ChildStdout,
    /// Filled by a dedicated drain thread so a verbose child can never block
    /// on a full stderr pipe while the parent is waiting on stdout.
    stderr: Arc<Mutex<String>>,
    stderr_reader: Option<JoinHandle<()>>,
    pending_bytes: Vec<u8>,
    eof: bool,
}

impl Av3aProcessBackend {
    fn open(
        executable: OsString,
        path: &Path,
        sample_rate: u32,
        channels: u16,
        position: Duration,
    ) -> Result<Self, DecodeError> {
        let (child, stdout, stderr, stderr_reader) =
            spawn_av3a_process(&executable, path, position).map_err(|source| {
                DecodeError::Open {
                    path: path.to_path_buf(),
                    source,
                }
            })?;
        Ok(Self {
            executable,
            path: path.to_path_buf(),
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
            child,
            stdout,
            stderr,
            stderr_reader: Some(stderr_reader),
            pending_bytes: Vec::with_capacity(
                AV3A_PCM_FRAMES_PER_CHUNK
                    .saturating_mul(usize::from(channels.max(1)))
                    .saturating_mul(4),
            ),
            eof: false,
        })
    }

    fn restart(&mut self, position: Duration) -> Result<(), DecodeError> {
        self.stop_child();
        let (child, stdout, stderr, stderr_reader) =
            spawn_av3a_process(&self.executable, &self.path, position).map_err(|error| {
                DecodeError::Seek {
                    path: self.path.clone(),
                    reason: format!("无法重启 AV3A 解码后端: {error}"),
                }
            })?;
        self.child = child;
        self.stdout = stdout;
        self.stderr = stderr;
        self.stderr_reader = Some(stderr_reader);
        self.pending_bytes.clear();
        self.eof = false;
        Ok(())
    }

    fn stop_child(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.stderr_reader.take() {
            let _ = reader.join();
        }
    }

    fn next_chunk_into(&mut self, samples: &mut Vec<f32>) -> Result<bool, DecodeError> {
        if self.eof && self.pending_bytes.is_empty() {
            return Ok(false);
        }

        let target_bytes = AV3A_PCM_FRAMES_PER_CHUNK
            .saturating_mul(usize::from(self.channels))
            .saturating_mul(4);
        let mut read_buffer = [0_u8; 16 * 1024];

        while self.pending_bytes.len() < target_bytes && !self.eof {
            let read = self
                .stdout
                .read(&mut read_buffer)
                .map_err(|error| DecodeError::Decode {
                    path: self.path.clone(),
                    reason: format!("读取 AV3A PCM 管道失败: {error}"),
                })?;
            if read == 0 {
                self.eof = true;
                let status = self.child.wait().map_err(|error| DecodeError::Decode {
                    path: self.path.clone(),
                    reason: format!("等待 AV3A 解码进程失败: {error}"),
                })?;
                if !status.success() {
                    if let Some(reader) = self.stderr_reader.take() {
                        let _ = reader.join();
                    }
                    let stderr = self
                        .stderr
                        .lock()
                        .map(|stderr| stderr.trim().to_owned())
                        .unwrap_or_default();
                    let detail = stderr.as_str();
                    return Err(DecodeError::Decode {
                        path: self.path.clone(),
                        reason: if detail.is_empty() {
                            format!(
                                "AV3A 后端退出码 {status}。当前 ffmpeg 很可能没有编译 libarcdav3a/AVS3AudioDec"
                            )
                        } else {
                            format!("AV3A 后端失败: {detail}")
                        },
                    });
                }
                break;
            }
            self.pending_bytes.extend_from_slice(&read_buffer[..read]);
        }

        let complete_bytes = self.pending_bytes.len() / 4 * 4;
        if complete_bytes == 0 {
            return Ok(false);
        }

        let mut raw = self.pending_bytes.split_off(complete_bytes);
        std::mem::swap(&mut raw, &mut self.pending_bytes);
        samples.clear();
        samples.reserve(raw.len() / 4);
        for bytes in raw.chunks_exact(4) {
            samples.push(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        }

        let channels = usize::from(self.channels);
        let complete_samples = samples.len() / channels * channels;
        samples.truncate(complete_samples);
        Ok(!samples.is_empty())
    }
}

impl Drop for Av3aProcessBackend {
    fn drop(&mut self) {
        self.stop_child();
    }
}

enum DecoderBackend {
    Symphonia(SymphoniaBackend),
    Av3aRust(Av3aRustBackend),
    Av3aProcess(Av3aProcessBackend),
}

pub struct DecoderStream {
    path: PathBuf,
    backend: DecoderBackend,
    info: AudioFormatInfo,
    spatial_layout_hint: Option<ChannelLayout>,
    decoded_frames: u64,
}

impl DecoderStream {
    pub fn open(path: &Path) -> Result<Self, DecodeError> {
        let av3a = if progressive::lookup(path).is_some() {
            // Non-streamable AVS3 containers use the full-download fallback.
            None
        } else {
            probe_av3a_path(path).map_err(|source| DecodeError::Open {
                path: path.to_path_buf(),
                source,
            })?
        };
        if let Some(entry) = av3a {
            let mut spatial_layout_hint = avs3_spatial_layout_hint(&entry.decoder_config);

            // Lossless is a deliberate codec capability gate, not an alternate-backend probe miss.
            // Keep the Chapter 8 path explicit so an unsupported Lossless M4A never launches an
            // external decoder after the pure-Rust preflight has already classified the stream.
            if matches!(
                parse_dca3(&entry.decoder_config),
                Ok(Avs3SpecificConfig::Lossless(_))
            ) {
                return Err(DecodeError::Unsupported {
                    path: path.to_path_buf(),
                    reason: "AVS3-P3 Lossless Chapter 8 尚未完成 bit-exact syntax/reconstruction/vector 闭合，decoder gate 保持关闭"
                        .into(),
                });
            }

            match Av3aIsoBmffDemuxer::open(path) {
                Ok(Some(demuxer)) => match Av3aRustBackend::from_demuxer(demuxer) {
                    Ok(Some(backend)) => {
                        if spatial_layout_hint.is_none() {
                            spatial_layout_hint = channel_configuration_to_spatial_layout(
                                backend.channel_configuration(),
                            );
                        }
                        let sample_rate = backend.sample_rate();
                        let channels = backend.channels();
                        let sample_count = backend.sample_count();
                        let duration = backend.duration();
                        tracing::info!(
                            path = %path.display(),
                            sample_rate,
                            channels,
                            sample_count,
                            ?spatial_layout_hint,
                            "AV3A / Audio Vivid 已启用 pure-Rust 解码"
                        );
                        return Ok(Self {
                            path: path.to_path_buf(),
                            backend: DecoderBackend::Av3aRust(backend),
                            info: AudioFormatInfo {
                                sample_rate,
                                total_frames: None,
                                container_duration: Some(duration),
                                channels,
                            },
                            spatial_layout_hint,
                            decoded_frames: 0,
                        });
                    }
                    Ok(None) => {}
                    Err(error) => {
                        return Err(DecodeError::Decode {
                            path: path.to_path_buf(),
                            reason: error.to_string(),
                        });
                    }
                },
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                    tracing::debug!(
                        path = %path.display(),
                        reason = %error,
                        "AV3A 容器超出当前 pure-Rust demux 支持范围，回退外部后端"
                    );
                }
                Err(error) => {
                    return Err(DecodeError::Probe {
                        path: path.to_path_buf(),
                        reason: error.to_string(),
                    });
                }
            }

            let sample_rate = entry.sample_rate;
            let channels = entry.channels;
            let executable = resolve_av3a_decoder()
                .ok_or_else(|| DecodeError::Av3aBackend(path.to_path_buf()))?;
            let backend =
                Av3aProcessBackend::open(executable, path, sample_rate, channels, Duration::ZERO)
                    .map_err(|error| match error {
                    DecodeError::Open { .. } => DecodeError::Av3aBackend(path.to_path_buf()),
                    other => other,
                })?;
            tracing::info!(
                path = %path.display(),
                sample_rate,
                channels,
                ?spatial_layout_hint,
                dca3_bytes = entry.decoder_config.len(),
                "AV3A / Audio Vivid 当前 profile/layout 使用 FFmpeg fallback"
            );
            return Ok(Self {
                path: path.to_path_buf(),
                backend: DecoderBackend::Av3aProcess(backend),
                info: AudioFormatInfo {
                    sample_rate,
                    total_frames: None,
                    container_duration: None,
                    channels,
                },
                spatial_layout_hint,
                decoded_frames: 0,
            });
        }

        Self::open_symphonia(path)
    }

    fn open_symphonia(path: &Path) -> Result<Self, DecodeError> {
        let file = File::open(path).map_err(|source| DecodeError::Open {
            path: path.to_path_buf(),
            source,
        })?;
        let source: Box<dyn symphonia::core::io::MediaSource> =
            if let Some(session) = progressive::lookup(path) {
                Box::new(
                    ProgressiveMediaSource::open(path, session).map_err(|source| {
                        DecodeError::Open {
                            path: path.to_path_buf(),
                            source,
                        }
                    })?,
                )
            } else {
                Box::new(file)
            };
        let source = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        if let Some(extension) = path.extension().and_then(|value| value.to_str()) {
            hint.with_extension(extension);
        }
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                source,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|error| DecodeError::Probe {
                path: path.to_path_buf(),
                reason: error.to_string(),
            })?;

        let (track_id, codec_params, total_frames, container_duration) = {
            let track = format
                .default_track(TrackType::Audio)
                .ok_or_else(|| DecodeError::MissingTrack(path.to_path_buf()))?;
            let codec_params = track
                .codec_params
                .as_ref()
                .and_then(|params| params.audio())
                .cloned()
                .ok_or_else(|| DecodeError::MissingTrack(path.to_path_buf()))?;
            let container_duration = match (track.time_base, track.duration) {
                (Some(time_base), Some(duration)) => {
                    time_base.calc_duration(duration).and_then(|time| {
                        let seconds = time.as_secs_f64();
                        (seconds.is_finite() && seconds > 0.0)
                            .then(|| Duration::from_secs_f64(seconds))
                    })
                }
                _ => None,
            };
            (track.id, codec_params, track.num_frames, container_duration)
        };

        let info = AudioFormatInfo {
            sample_rate: codec_params.sample_rate.unwrap_or(48_000),
            total_frames,
            container_duration,
            channels: codec_params
                .channels
                .as_ref()
                .map_or(2, |channels| channels.count() as u16),
        };
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&codec_params, &DecoderOptions::default())
            .map_err(|error| DecodeError::Probe {
                path: path.to_path_buf(),
                reason: error.to_string(),
            })?;
        // Prefer the decoder's normalized channel map because codec-specific decoders (AAC/Vorbis
        // in particular) may turn an encoded channel order into Symphonia's canonical positioned
        // order during construction. A second opportunity exists on every decoded frame below,
        // because some codecs only publish their final channel map in the decoded SignalSpec.
        let spatial_layout_hint =
            symphonia_spatial_layout_hint(decoder.codec_params().channels.as_ref())
                .or_else(|| symphonia_spatial_layout_hint(codec_params.channels.as_ref()));

        Ok(Self {
            path: path.to_path_buf(),
            backend: DecoderBackend::Symphonia(SymphoniaBackend {
                format,
                decoder,
                track_id,
            }),
            info,
            spatial_layout_hint,
            decoded_frames: 0,
        })
    }

    #[cfg(test)]
    pub fn info(&self) -> &AudioFormatInfo {
        &self.info
    }

    /// Explicit codec/container layout metadata suitable for the native spatial renderer.
    ///
    /// This deliberately returns `None` for channel counts that are ambiguous without metadata
    /// (notably 10ch, which AVS3 can encode as either 5.1.4 or 7.1.2). Callers must never infer a
    /// height layout from the bare channel count when this hint is absent.
    pub fn spatial_layout_hint(&self) -> Option<ChannelLayout> {
        self.spatial_layout_hint
    }

    pub fn duration(&self) -> Option<Duration> {
        self.info
            .total_frames
            .map(|frames| {
                Duration::from_secs_f64(frames as f64 / f64::from(self.info.sample_rate.max(1)))
            })
            .or(self.info.container_duration)
    }

    pub fn next_chunk(&mut self) -> Result<Option<DecodedChunk>, DecodeError> {
        let mut samples = Vec::new();
        let Some((sample_rate, channels)) = self.next_chunk_into(&mut samples)? else {
            return Ok(None);
        };
        Ok(Some(DecodedChunk {
            samples,
            sample_rate,
            channels,
        }))
    }

    pub fn next_chunk_into(
        &mut self,
        samples: &mut Vec<f32>,
    ) -> Result<Option<(u32, u16)>, DecodeError> {
        let (sample_rate, channels, decoded_layout_hint) = match &mut self.backend {
            DecoderBackend::Symphonia(backend) => loop {
                let packet = match backend.format.next_packet() {
                    Ok(Some(packet)) => packet,
                    Ok(None) => return Ok(None),
                    Err(SymphoniaError::ResetRequired) => {
                        backend.decoder.reset();
                        continue;
                    }
                    Err(SymphoniaError::IoError(error))
                        if error.kind() == io::ErrorKind::WouldBlock =>
                    {
                        return Err(DecodeError::Buffering);
                    }
                    Err(SymphoniaError::IoError(error))
                        if error.kind() == io::ErrorKind::UnexpectedEof =>
                    {
                        return Ok(None);
                    }
                    Err(SymphoniaError::IoError(error)) => {
                        return Err(DecodeError::Decode {
                            path: self.path.clone(),
                            reason: error.to_string(),
                        });
                    }
                    Err(error) => {
                        return Err(DecodeError::Decode {
                            path: self.path.clone(),
                            reason: error.to_string(),
                        });
                    }
                };
                if packet.track_id != backend.track_id {
                    continue;
                }
                let decoded = match backend.decoder.decode(&packet) {
                    Ok(decoded) => decoded,
                    Err(SymphoniaError::DecodeError(_)) => continue,
                    Err(error) => {
                        return Err(DecodeError::Decode {
                            path: self.path.clone(),
                            reason: error.to_string(),
                        });
                    }
                };
                break decoded_to_f32_into(decoded, samples);
            },
            DecoderBackend::Av3aRust(backend) => {
                if !backend
                    .next_chunk_into(samples)
                    .map_err(|error| DecodeError::Decode {
                        path: self.path.clone(),
                        reason: error.to_string(),
                    })?
                {
                    return Ok(None);
                }
                (backend.sample_rate(), backend.channels(), None)
            }
            DecoderBackend::Av3aProcess(backend) => {
                if !backend.next_chunk_into(samples)? {
                    return Ok(None);
                }
                (backend.sample_rate, backend.channels, None)
            }
        };

        if let Some(layout) = decoded_layout_hint
            && self.spatial_layout_hint != Some(layout)
        {
            tracing::debug!(
                path = %self.path.display(),
                channels,
                ?layout,
                "从 Symphonia 解码帧恢复多声道扬声器布局"
            );
            self.spatial_layout_hint = Some(layout);
        }

        self.decoded_frames = self
            .decoded_frames
            .saturating_add(samples.len() as u64 / u64::from(channels.max(1)));
        Ok(Some((sample_rate, channels)))
    }

    pub fn seek(&mut self, position: Duration) -> Result<(), DecodeError> {
        self.seek_inner(position)?;
        // Only a successful playback seek resets the shared DSP timeline.
        request_transport_reset();
        Ok(())
    }

    pub(crate) fn seek_for_visualizer(&mut self, position: Duration) -> Result<(), DecodeError> {
        self.seek_inner(position)
    }

    fn seek_inner(&mut self, position: Duration) -> Result<(), DecodeError> {
        let resolved_position = match &mut self.backend {
            DecoderBackend::Symphonia(backend) => {
                let time = symphonia::core::units::Time::try_from_secs_f64(position.as_secs_f64())
                    .ok_or_else(|| DecodeError::Seek {
                        path: self.path.clone(),
                        reason: "定位时间超出范围".into(),
                    })?;
                backend
                    .format
                    .seek(
                        SeekMode::Coarse,
                        SeekTo::Time {
                            time,
                            track_id: Some(backend.track_id),
                        },
                    )
                    .map_err(|error| DecodeError::Seek {
                        path: self.path.clone(),
                        reason: error.to_string(),
                    })?;
                backend.decoder.reset();
                position
            }
            DecoderBackend::Av3aRust(backend) => {
                backend.seek(position).map_err(|error| DecodeError::Seek {
                    path: self.path.clone(),
                    reason: error.to_string(),
                })?
            }
            DecoderBackend::Av3aProcess(backend) => {
                backend.restart(position)?;
                position
            }
        };

        self.decoded_frames =
            (resolved_position.as_secs_f64() * self.info.sample_rate.max(1) as f64) as u64;
        Ok(())
    }

    pub fn position(&self) -> Duration {
        Duration::from_secs_f64(self.decoded_frames as f64 / self.info.sample_rate.max(1) as f64)
    }
}

fn avs3_spatial_layout_hint(decoder_config: &[u8]) -> Option<ChannelLayout> {
    let Avs3SpecificConfig::GeneralFullRate(config) = parse_dca3(decoder_config).ok()? else {
        return None;
    };
    channel_configuration_to_spatial_layout(config.channel_configuration)
}

#[inline]
fn channel_configuration_to_spatial_layout(
    configuration: Option<ChannelConfiguration>,
) -> Option<ChannelLayout> {
    match configuration? {
        ChannelConfiguration::Surround5_1 => Some(ChannelLayout::Surround5_1),
        ChannelConfiguration::Surround7_1 => Some(ChannelLayout::Surround7_1),
        ChannelConfiguration::Surround5_1_2 => Some(ChannelLayout::Surround5_1_2),
        ChannelConfiguration::Surround5_1_4 => Some(ChannelLayout::Surround5_1_4),
        ChannelConfiguration::Surround7_1_2 => Some(ChannelLayout::Surround7_1_2),
        ChannelConfiguration::Surround7_1_4 => Some(ChannelLayout::Surround7_1_4),
        _ => None,
    }
}

/// Convert only explicit Symphonia speaker-position metadata into layouts whose canonical PCM
/// order is identical to `SpeakerLayout`. Discrete/custom/Ambisonic signals intentionally remain
/// unknown: a bare channel count is not enough to decide whether e.g. ten channels are 5.1.4,
/// 7.1.2, objects, or something application-specific.
#[inline]
fn symphonia_spatial_layout_hint(channels: Option<&Channels>) -> Option<ChannelLayout> {
    let Channels::Positioned(positions) = channels? else {
        return None;
    };

    let front =
        Position::FRONT_LEFT | Position::FRONT_RIGHT | Position::FRONT_CENTER | Position::LFE1;
    let rear = Position::REAR_LEFT | Position::REAR_RIGHT;
    let side = Position::SIDE_LEFT | Position::SIDE_RIGHT;
    let top_front = Position::TOP_FRONT_LEFT | Position::TOP_FRONT_RIGHT;
    let top_rear = Position::TOP_REAR_LEFT | Position::TOP_REAR_RIGHT;
    let height = top_front | top_rear;

    if *positions == front | rear || *positions == front | side {
        Some(ChannelLayout::Surround5_1)
    } else if *positions == front | rear | side {
        Some(ChannelLayout::Surround7_1)
    } else if *positions == front | rear | top_front || *positions == front | side | top_front {
        Some(ChannelLayout::Surround5_1_2)
    } else if *positions == front | rear | height || *positions == front | side | height {
        Some(ChannelLayout::Surround5_1_4)
    } else if *positions == front | rear | side | top_front {
        Some(ChannelLayout::Surround7_1_2)
    } else if *positions == front | rear | side | height {
        Some(ChannelLayout::Surround7_1_4)
    } else {
        None
    }
}

fn resolve_av3a_decoder() -> Option<OsString> {
    if let Some(path) = std::env::var_os("YINQIDAO_AVS3_DECODER")
        && !path.is_empty()
    {
        return Some(path);
    }

    for candidate in [
        "ffmpeg-av3a.exe",
        "tools/ffmpeg-av3a.exe",
        "av3a/ffmpeg.exe",
        "ffmpeg-av3a",
        "tools/ffmpeg-av3a",
        "av3a/ffmpeg",
    ] {
        if Path::new(candidate).is_file() {
            return Some(OsString::from(candidate));
        }
    }

    Some(OsString::from("ffmpeg"))
}

#[allow(clippy::type_complexity)]
fn spawn_av3a_process(
    executable: &OsString,
    path: &Path,
    position: Duration,
) -> io::Result<(Child, ChildStdout, Arc<Mutex<String>>, JoinHandle<()>)> {
    let mut command = Command::new(executable);
    command
        .arg("-hide_banner")
        .arg("-nostdin")
        .arg("-loglevel")
        .arg("error");
    if !position.is_zero() {
        command
            .arg("-ss")
            .arg(format!("{:.6}", position.as_secs_f64()));
    }
    command
        .arg("-i")
        .arg(path)
        .arg("-map")
        .arg("0:a:0")
        .arg("-vn")
        .arg("-sn")
        .arg("-dn")
        .arg("-c:a")
        .arg("pcm_f32le")
        .arg("-f")
        .arg("f32le")
        .arg("pipe:1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("AV3A decoder stdout pipe unavailable"));
    };
    let Some(mut stderr_pipe) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("AV3A decoder stderr pipe unavailable"));
    };
    let stderr = Arc::new(Mutex::new(String::new()));
    let stderr_target = stderr.clone();
    let stderr_reader = thread::Builder::new()
        .name("yinqidao-av3a-stderr".into())
        .spawn(move || {
            let mut chunk = [0_u8; 4096];
            loop {
                match stderr_pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        let Ok(mut captured) = stderr_target.lock() else {
                            break;
                        };
                        let remaining = AV3A_STDERR_CAPTURE_BYTES.saturating_sub(captured.len());
                        if remaining > 0 {
                            captured
                                .push_str(&String::from_utf8_lossy(&chunk[..read.min(remaining)]));
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        })?;
    Ok((child, stdout, stderr, stderr_reader))
}

#[cfg(test)]
pub fn probe_file(path: &Path) -> Result<AudioFormatInfo, DecodeError> {
    Ok(DecoderStream::open(path)?.info().clone())
}

#[cfg(test)]
pub fn decode_to_pcm(path: &Path) -> Result<DecodedChunk, DecodeError> {
    let mut decoder = DecoderStream::open(path)?;
    let info = decoder.info().clone();
    let mut samples = Vec::new();
    while let Some(chunk) = decoder.next_chunk()? {
        samples.extend(chunk.samples);
    }
    Ok(DecodedChunk {
        samples,
        sample_rate: info.sample_rate,
        channels: info.channels,
    })
}

fn decoded_to_f32_into(
    decoded: GenericAudioBufferRef<'_>,
    samples: &mut Vec<f32>,
) -> (u32, u16, Option<ChannelLayout>) {
    let spec = decoded.spec().clone();
    let channels = spec.channels().count() as u16;
    let sample_rate = spec.rate();
    let spatial_layout_hint = symphonia_spatial_layout_hint(Some(spec.channels()));
    let sample_count = decoded.samples_interleaved();
    if samples.len() < sample_count {
        // Grow with initialization only when the reusable buffer is smaller
        // than this packet; equal/shrinking packets avoid zeroing the tail
        // that the interleaved copy immediately overwrites.
        samples.resize(sample_count, 0.0);
    } else {
        samples.truncate(sample_count);
    }
    decoded.copy_to_slice_interleaved(samples);
    (sample_rate, channels, spatial_layout_hint)
}

#[cfg(test)]
mod tests {
    use std::{fs, time::SystemTime};

    use super::*;
    use yinqidao_codec_avs3::probe_av3a_bytes;

    fn pcm_wav() -> Vec<u8> {
        let samples = [0i16, 8_000, -8_000, 0];
        let data_size = samples.len() * 2;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36u32 + data_size as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&8_000u32.to_le_bytes());
        bytes.extend_from_slice(&16_000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data_size as u32).to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn wav_probe_and_decode_return_f32_pcm() {
        let suffix = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("yinqidao-{suffix}.wav"));
        fs::write(&path, pcm_wav()).expect("wav");
        let info = probe_file(&path).expect("probe");
        assert_eq!(info.sample_rate, 8_000);
        assert_eq!(info.channels, 1);
        assert_eq!(info.total_frames, Some(4));
        let decoder = DecoderStream::open(&path).expect("decoder");
        assert_eq!(decoder.duration(), Some(Duration::from_micros(500)));
        assert_eq!(decoder.spatial_layout_hint(), None);
        let decoded = decode_to_pcm(&path).expect("decode");
        assert_eq!(decoded.samples.len(), 4);
        assert!(decoded.samples.iter().any(|sample| sample.abs() > 0.1));
        fs::remove_file(path).expect("cleanup");
    }

    #[test]
    fn av3a_sample_entry_reports_7_1_4_metadata() {
        let mut bytes = vec![0_u8; 64];
        bytes[4..8].copy_from_slice(&(60_u32).to_be_bytes());
        bytes[8..12].copy_from_slice(b"av3a");
        bytes[18..20].copy_from_slice(&1_u16.to_be_bytes());
        bytes[28..30].copy_from_slice(&12_u16.to_be_bytes());
        bytes[36..40].copy_from_slice(&(44_100_u32 << 16).to_be_bytes());
        let entry = probe_av3a_bytes(&bytes).expect("av3a");
        assert_eq!((entry.sample_rate, entry.channels), (44_100, 12));
    }

    #[test]
    fn avs3_channel_configuration_preserves_supported_native_beds() {
        assert_eq!(
            channel_configuration_to_spatial_layout(Some(ChannelConfiguration::Surround5_1)),
            Some(ChannelLayout::Surround5_1)
        );
        assert_eq!(
            channel_configuration_to_spatial_layout(Some(ChannelConfiguration::Surround7_1)),
            Some(ChannelLayout::Surround7_1)
        );
        assert_eq!(
            channel_configuration_to_spatial_layout(Some(ChannelConfiguration::Surround5_1_2)),
            Some(ChannelLayout::Surround5_1_2)
        );
        assert_eq!(
            channel_configuration_to_spatial_layout(Some(ChannelConfiguration::Surround5_1_4)),
            Some(ChannelLayout::Surround5_1_4)
        );
        assert_eq!(
            channel_configuration_to_spatial_layout(Some(ChannelConfiguration::Surround7_1_2)),
            Some(ChannelLayout::Surround7_1_2)
        );
        assert_eq!(
            channel_configuration_to_spatial_layout(Some(ChannelConfiguration::Surround7_1_4)),
            Some(ChannelLayout::Surround7_1_4)
        );
        assert_eq!(channel_configuration_to_spatial_layout(None), None);
    }

    #[test]
    fn symphonia_positioned_surround_layouts_are_preserved() {
        let front =
            Position::FRONT_LEFT | Position::FRONT_RIGHT | Position::FRONT_CENTER | Position::LFE1;
        let rear = Position::REAR_LEFT | Position::REAR_RIGHT;
        let side = Position::SIDE_LEFT | Position::SIDE_RIGHT;
        let top_front = Position::TOP_FRONT_LEFT | Position::TOP_FRONT_RIGHT;
        let top_rear = Position::TOP_REAR_LEFT | Position::TOP_REAR_RIGHT;
        let height = top_front | top_rear;

        for positions in [front | rear, front | side] {
            let channels = Channels::Positioned(positions);
            assert_eq!(
                symphonia_spatial_layout_hint(Some(&channels)),
                Some(ChannelLayout::Surround5_1)
            );
        }

        let channels = Channels::Positioned(front | rear | side);
        assert_eq!(
            symphonia_spatial_layout_hint(Some(&channels)),
            Some(ChannelLayout::Surround7_1)
        );

        for positions in [front | rear | top_front, front | side | top_front] {
            let channels = Channels::Positioned(positions);
            assert_eq!(
                symphonia_spatial_layout_hint(Some(&channels)),
                Some(ChannelLayout::Surround5_1_2)
            );
        }

        for positions in [front | rear | height, front | side | height] {
            let channels = Channels::Positioned(positions);
            assert_eq!(
                symphonia_spatial_layout_hint(Some(&channels)),
                Some(ChannelLayout::Surround5_1_4)
            );
        }

        let channels = Channels::Positioned(front | rear | side | top_front);
        assert_eq!(
            symphonia_spatial_layout_hint(Some(&channels)),
            Some(ChannelLayout::Surround7_1_2)
        );

        let channels = Channels::Positioned(front | rear | side | height);
        assert_eq!(
            symphonia_spatial_layout_hint(Some(&channels)),
            Some(ChannelLayout::Surround7_1_4)
        );
    }

    #[test]
    fn symphonia_ambiguous_or_non_positioned_channels_are_not_guessed() {
        let discrete = Channels::Discrete(6);
        let ambisonic = Channels::Ambisonic(2);
        assert_eq!(symphonia_spatial_layout_hint(Some(&discrete)), None);
        assert_eq!(symphonia_spatial_layout_hint(Some(&ambisonic)), None);
        assert_eq!(symphonia_spatial_layout_hint(None), None);

        let partial_height = Channels::Positioned(
            Position::FRONT_LEFT
                | Position::FRONT_RIGHT
                | Position::FRONT_CENTER
                | Position::LFE1
                | Position::REAR_LEFT
                | Position::REAR_RIGHT
                | Position::TOP_FRONT_LEFT,
        );
        assert_eq!(symphonia_spatial_layout_hint(Some(&partial_height)), None);
    }

    #[test]
    fn missing_file_has_a_clear_error() {
        let error = probe_file(Path::new("missing-audio-file.flac")).expect_err("must fail");
        assert!(error.to_string().contains("无法打开音频文件"));
    }
}
