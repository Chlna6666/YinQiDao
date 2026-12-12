use std::fs;

use crossbeam_channel::unbounded;

use super::*;

#[allow(clippy::type_complexity)]
fn test_worker(
    ring_capacity: usize,
) -> (
    AudioWorker,
    ringbuf::HeapCons<f32>,
    Arc<CommandQueue<PlayerCommand>>,
    Arc<AtomicBool>,
    Arc<AtomicBool>,
) {
    let command_queue = Arc::new(CommandQueue::new());
    let (event_tx, _event_rx) = unbounded();
    let ring = HeapRb::<f32>::new(ring_capacity);
    let (producer, consumer) = ring.split();
    let flush = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let worker = AudioWorker::new(
        command_queue.clone(),
        event_tx,
        producer,
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(PlayerSnapshot::default())),
        flush.clone(),
        paused.clone(),
        Arc::new(AtomicU64::new(0)),
        AudioWorkerConfig {
            output_rate: 8_000,
            eq: EqSettings::default(),
            spatial: SpatialSettings::default(),
        },
    );
    (worker, consumer, command_queue, flush, paused)
}

#[allow(clippy::type_complexity)]
fn test_worker_with_events(
    ring_capacity: usize,
) -> (
    AudioWorker,
    ringbuf::HeapCons<f32>,
    Arc<CommandQueue<PlayerCommand>>,
    crossbeam_channel::Receiver<PlayerEvent>,
) {
    let command_queue = Arc::new(CommandQueue::new());
    let (event_tx, event_rx) = unbounded();
    let ring = HeapRb::<f32>::new(ring_capacity);
    let (producer, consumer) = ring.split();
    let worker = AudioWorker::new(
        command_queue.clone(),
        event_tx,
        producer,
        Arc::new(RwLock::new(HashMap::new())),
        Arc::new(RwLock::new(PlayerSnapshot::default())),
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
        AudioWorkerConfig {
            output_rate: 8_000,
            eq: EqSettings::default(),
            spatial: SpatialSettings::default(),
        },
    );
    (worker, consumer, command_queue, event_rx)
}

fn test_track(id: TrackId, path: std::path::PathBuf) -> Track {
    Track::new(crate::model::TrackData {
        id,
        path,
        title: format!("Track {id}"),
        artist: String::new(),
        album: String::new(),
        year: None,
        genre: None,
        duration_ms: 0,
        codec: "pcm".into(),
        sample_rate: 8_000,
        channels: 1,
        artwork_key: None,
    })
}

fn pcm_wav() -> Vec<u8> {
    let samples = [0i16; 800];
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
fn pcm_ring_capacity_has_bounded_cpu_stall_headroom() {
    // 500ms decoded PCM absorbs short scheduler stalls without changing the
    // WASAPI output period or retaining stale audio across Seek/Next.
    // 96kHz stereo requires 96_000 f32 samples, ~375KiB.
    assert_eq!(pcm_ring_capacity(48_000), 48_000);
    assert_eq!(pcm_ring_capacity(8_000), 8_000);
    assert_eq!(pcm_ring_capacity(96_000), 96_000);
}

#[test]
fn output_underrun_telemetry_is_lock_free_and_not_counted_while_paused() {
    let ring = HeapRb::<f32>::new(16);
    let (mut prod, cons) = ring.split();
    prod.push_slice(&[0.1, -0.1, 0.2, -0.2]);
    let flush = AtomicBool::new(false);
    let paused = AtomicBool::new(false);
    let audible = AtomicU64::new(2);
    let underruns = AtomicU64::new(0);
    let event_ring = HeapRb::<OutputUnderrunEvent>::new(4);
    let (mut event_prod, mut event_cons) = event_ring.split();
    let seek_generation = AtomicU64::new(7);
    let dropped = AtomicU64::new(0);
    observe_output_underrun(
        12,
        2,
        &cons,
        &flush,
        &paused,
        &audible,
        &underruns,
        &mut event_prod,
        &seek_generation,
        &dropped,
    );
    assert_eq!(underruns.load(Ordering::Relaxed), 4);
    let event = event_cons.try_pop().expect("one underrun event");
    assert_eq!(event.available_frames, 2);
    assert_eq!(event.requested_frames, 6);
    assert_eq!(event.deficit_frames, 4);
    assert_eq!(event.seek_generation, 7);
    paused.store(true, Ordering::Release);
    observe_output_underrun(
        12,
        2,
        &cons,
        &flush,
        &paused,
        &audible,
        &underruns,
        &mut event_prod,
        &seek_generation,
        &dropped,
    );
    assert_eq!(underruns.load(Ordering::Relaxed), 4);
    paused.store(false, Ordering::Release);
    flush.store(true, Ordering::Release);
    observe_output_underrun(
        12,
        2,
        &cons,
        &flush,
        &paused,
        &audible,
        &underruns,
        &mut event_prod,
        &seek_generation,
        &dropped,
    );
    assert_eq!(underruns.load(Ordering::Relaxed), 4);
    assert!(event_cons.try_pop().is_none());
}

#[test]
fn bulk_pcm_read_keeps_channels_aligned_and_leaves_remainder_silent() {
    let ring = HeapRb::<f32>::new(16);
    let (mut prod, mut cons) = ring.split();
    assert_eq!(prod.push_slice(&[0.1, -0.1, 0.2, -0.2]), 4);
    let flush = AtomicBool::new(false);
    let paused = AtomicBool::new(false);
    let audible = AtomicU64::new(0);
    let mut output = [9.0f32; 8];
    let mut observed = [0.0; 8];
    fill_f32(
        &mut output,
        2,
        &mut cons,
        &flush,
        &paused,
        &audible,
        0.01,
        |pcm| observed.copy_from_slice(pcm),
    );
    assert_eq!(&observed[..4], &[0.1, -0.1, 0.2, -0.2]);
    assert_eq!(output[0], 0.1 * 0.01);
    assert_eq!(output[1], -0.1 * 0.01);
    assert_eq!(output[2], 0.2 * 0.01);
    assert_eq!(output[3], -0.2 * 0.01);
    assert_eq!(&output[4..], &[0.0; 4]);
    assert_eq!(audible.load(Ordering::Relaxed), 2);
}

#[test]
fn output_converters_fill_silence_without_allocating() {
    let ring = HeapRb::<f32>::new(16);
    let (_, mut consumer) = ring.split();
    let flush = AtomicBool::new(false);
    let paused = AtomicBool::new(false);
    let audible_frames = AtomicU64::new(0);
    let mut samples = [1i16, 1i16, 1i16, 1i16];
    fill_i16(
        &mut samples,
        2,
        &mut consumer,
        &flush,
        &paused,
        &audible_frames,
        1.0,
        |_| {},
    );
    assert_eq!(samples, [0, 0, 0, 0]);
    assert_eq!(audible_frames.load(Ordering::Acquire), 0);
}

#[test]
fn audible_clock_advances_only_for_consumed_pcm_frames() {
    let ring = HeapRb::<f32>::new(8);
    let (mut producer, mut consumer) = ring.split();
    producer.try_push(0.25).expect("left");
    producer.try_push(-0.25).expect("right");
    producer.try_push(0.5).expect("left");
    producer.try_push(-0.5).expect("right");

    let flush = AtomicBool::new(false);
    let paused = AtomicBool::new(false);
    let audible_frames = AtomicU64::new(0);
    let mut output = [0.0f32; 6];
    fill_f32(
        &mut output,
        2,
        &mut consumer,
        &flush,
        &paused,
        &audible_frames,
        1.0,
        |_| {},
    );

    assert_eq!(audible_frames.load(Ordering::Acquire), 2);
    assert_eq!(&output[..4], &[0.25, -0.25, 0.5, -0.5]);
    assert_eq!(&output[4..], &[0.0, 0.0]);
}

#[test]
fn full_output_ring_keeps_worker_playing() {
    let suffix = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("yinqidao-backpressure-{suffix}.wav"));
    fs::write(&path, pcm_wav()).expect("wav");

    let (event_tx, _event_rx) = unbounded();
    let command_queue = Arc::new(CommandQueue::new());
    let ring = HeapRb::<f32>::new(2);
    let (producer, mut consumer) = ring.split();
    let tracks = Arc::new(RwLock::new(HashMap::new()));
    let snapshot = Arc::new(RwLock::new(PlayerSnapshot::default()));
    let flush = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let mut worker = AudioWorker::new(
        command_queue,
        event_tx,
        producer,
        tracks,
        snapshot,
        flush,
        paused,
        Arc::new(AtomicU64::new(0)),
        AudioWorkerConfig {
            output_rate: 8_000,
            eq: EqSettings::default(),
            spatial: SpatialSettings::default(),
        },
    );
    worker.decoder = Some(DecoderStream::open(&path).expect("decoder"));
    worker.state = PlaybackState::Playing;

    let draining = Arc::new(AtomicBool::new(true));
    let drain_flag = draining.clone();
    let drain_thread = thread::spawn(move || {
        while drain_flag.load(Ordering::Acquire) {
            while consumer.try_pop().is_some() {}
            thread::yield_now();
        }
    });
    let decoded = worker.decode_next();
    draining.store(false, Ordering::Release);
    drain_thread.join().expect("drain thread");
    assert!(decoded.expect("decode chunk"));
    assert_eq!(worker.state, PlaybackState::Playing);
    fs::remove_file(path).expect("cleanup");
}

#[test]
fn set_queue_reanchors_index_to_current_track() {
    let (mut worker, _consumer, _command_tx, _flush, _paused) = test_worker(8);
    worker.queue = Arc::new(vec![1, 2, 3]);
    worker.queue_index = 1;
    worker.current_track = Some(2);
    worker.state = PlaybackState::Playing;

    worker.handle_command(PlayerCommand::SetQueue(Arc::new(vec![2, 3])));

    assert_eq!(worker.current_track, Some(2));
    assert_eq!(worker.queue_index, 0);
    assert_eq!(worker.state, PlaybackState::Playing);
}

#[test]
fn queue_position_preserves_first_duplicate_semantics() {
    let (mut worker, _consumer, _command_tx, _flush, _paused) = test_worker(8);

    worker.handle_command(PlayerCommand::SetQueue(Arc::new(vec![7, 11, 7, 13])));

    assert_eq!(worker.queue_position(7), Some(0));
    assert_eq!(worker.queue_position(11), Some(1));
    assert_eq!(worker.queue_position(13), Some(3));
}

#[test]
fn volume_burst_keeps_latest_value_before_next_command() {
    let (mut worker, _consumer, command_tx, _flush, _paused) = test_worker(8);
    worker.state = PlaybackState::Playing;
    assert!(command_tx.push(PlayerCommand::SetVolume(0.1), can_coalesce_commands));
    assert!(command_tx.push(PlayerCommand::SetVolume(0.2), can_coalesce_commands));
    assert!(command_tx.push(PlayerCommand::Pause, can_coalesce_commands));

    assert!(worker.handle_commands());
    assert_eq!(worker.snapshot.read().expect("snapshot").volume, 0.2);
    assert_eq!(worker.state, PlaybackState::Paused);
}

#[test]
fn removing_current_track_stops_and_flushes_old_pcm() {
    let (mut worker, mut consumer, _command_tx, flush, paused) = test_worker(8);
    worker.queue = Arc::new(vec![1, 2, 3]);
    worker.queue_index = 1;
    worker.current_track = Some(2);
    worker.state = PlaybackState::Playing;
    worker.producer.try_push(0.75).expect("old pcm");
    worker.producer.try_push(-0.75).expect("old pcm");

    worker.handle_command(PlayerCommand::SetQueue(Arc::new(vec![1, 3])));

    assert_eq!(worker.current_track, None);
    assert_eq!(worker.queue_index, 0);
    assert_eq!(worker.state, PlaybackState::Stopped);
    assert!(flush.load(Ordering::Acquire));
    let mut output = [1.0f32, 1.0];
    fill_f32(
        &mut output,
        2,
        &mut consumer,
        flush.as_ref(),
        paused.as_ref(),
        worker.audible_frames.as_ref(),
        1.0,
        |_| {},
    );
    assert_eq!(output, [0.0, 0.0]);
}

#[test]
fn previous_after_current_removal_starts_at_new_queue_anchor() {
    let suffix = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("yinqidao-previous-{suffix}.wav"));
    fs::write(&path, pcm_wav()).expect("wav");
    let (mut worker, _consumer, _command_tx, _flush, _paused) = test_worker(8);
    worker
        .tracks
        .write()
        .expect("tracks")
        .insert(3, test_track(3, path.clone()));
    worker.queue = Arc::new(vec![1, 2, 3]);
    worker.queue_index = 1;
    worker.current_track = Some(2);
    worker.state = PlaybackState::Playing;

    worker.handle_command(PlayerCommand::SetQueue(Arc::new(vec![3])));
    worker.handle_command(PlayerCommand::Previous);

    assert_eq!(worker.current_track, Some(3));
    assert_eq!(worker.queue_index, 0);
    assert_eq!(worker.state, PlaybackState::Playing);
    fs::remove_file(path).expect("cleanup");
}

#[test]
fn failed_next_keeps_index_anchored_to_current_track() {
    let suffix = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let missing_path = std::env::temp_dir().join(format!("yinqidao-missing-next-{suffix}.wav"));
    let (mut worker, _consumer, _command_tx, _flush, _paused) = test_worker(8);
    worker
        .tracks
        .write()
        .expect("tracks")
        .insert(2, test_track(2, missing_path));
    worker.queue = Arc::new(vec![1, 2]);
    worker.queue_index = 0;
    worker.current_track = Some(1);
    worker.state = PlaybackState::Playing;

    worker.handle_command(PlayerCommand::Next);

    assert_eq!(worker.current_track, Some(1));
    assert_eq!(worker.queue_index, 0);
    assert_eq!(worker.state, PlaybackState::Error);
}

#[test]
fn next_at_end_stops_and_flushes_old_pcm() {
    let (mut worker, mut consumer, _command_tx, flush, paused) = test_worker(8);
    worker.queue = Arc::new(vec![1]);
    worker.queue_index = 0;
    worker.current_track = Some(1);
    worker.state = PlaybackState::Playing;
    worker.producer.try_push(0.5).expect("old pcm");
    worker.producer.try_push(-0.5).expect("old pcm");

    worker.handle_command(PlayerCommand::Next);

    assert_eq!(worker.current_track, Some(1));
    assert_eq!(worker.queue_index, 0);
    assert_eq!(worker.state, PlaybackState::Stopped);
    assert!(flush.load(Ordering::Acquire));
    let mut output = [1.0f32, 1.0];
    fill_f32(
        &mut output,
        2,
        &mut consumer,
        flush.as_ref(),
        paused.as_ref(),
        worker.audible_frames.as_ref(),
        1.0,
        |_| {},
    );
    assert_eq!(output, [0.0, 0.0]);
}

#[test]
fn pause_outputs_silence_without_dropping_pcm() {
    let (mut worker, mut consumer, _command_tx, flush, paused) = test_worker(8);
    worker.state = PlaybackState::Playing;
    worker.producer.try_push(0.6).expect("pcm left");
    worker.producer.try_push(0.4).expect("pcm right");

    worker.handle_command(PlayerCommand::Pause);
    assert_eq!(worker.state, PlaybackState::Paused);
    assert!(paused.load(Ordering::Acquire));

    let mut output = [1.0f32, 1.0];
    fill_f32(
        &mut output,
        2,
        &mut consumer,
        flush.as_ref(),
        paused.as_ref(),
        worker.audible_frames.as_ref(),
        1.0,
        |_| {},
    );
    assert_eq!(output, [0.0, 0.0]);
    assert_eq!(worker.audible_frames.load(Ordering::Acquire), 0);

    worker.handle_command(PlayerCommand::Play);
    assert!(!paused.load(Ordering::Acquire));
    fill_f32(
        &mut output,
        2,
        &mut consumer,
        flush.as_ref(),
        paused.as_ref(),
        worker.audible_frames.as_ref(),
        1.0,
        |_| {},
    );
    assert_eq!(output, [0.6, 0.4]);
    assert_eq!(worker.audible_frames.load(Ordering::Acquire), 1);
}

#[test]
fn restore_track_sets_queue_index_and_paused_state() {
    let (mut worker, _consumer, _command_tx, _flush, paused) = test_worker(8);
    let track_path = std::env::temp_dir().join("yinqidao_test_restore.wav");
    fs::write(&track_path, pcm_wav()).expect("write test wav");
    let track = test_track(42, track_path.clone());
    worker.tracks.write().unwrap().insert(42, track);
    worker.handle_command(PlayerCommand::SetQueue(Arc::new(vec![10, 42, 99])));

    worker.handle_command(PlayerCommand::RestoreTrack {
        track_id: 42,
        position: Duration::from_millis(50),
        play: false,
    });

    assert_eq!(worker.queue_index, 1);
    assert_eq!(worker.current_track, Some(42));
    assert_eq!(worker.state, PlaybackState::Paused);
    assert!(paused.load(Ordering::Acquire));
    let snapshot = worker.snapshot.read().unwrap().clone();
    assert_eq!(snapshot.state, PlaybackState::Paused);
    assert_eq!(snapshot.current_track.as_ref().map(|t| t.id), Some(42));
    assert_eq!(worker.audible_frames.load(Ordering::Acquire), 400);

    let _ = fs::remove_file(track_path);
}

#[test]
fn fade_out_in_reduces_pcm_in_the_real_tail_window() {
    let (mut worker, _consumer, _command_tx, _flush, _paused) = test_worker(8);
    let mut current = test_track(1, std::path::PathBuf::new());
    current.duration_ms = 1_000;
    worker.tracks.write().unwrap().insert(1, current);
    worker.queue = Arc::new(vec![1, 2]);
    worker.queue_index = 0;
    worker.current_track = Some(1);
    worker.transition = TrackTransitionSettings {
        enabled: true,
        mode: TransitionMode::FadeOutIn,
        duration_ms: 1_000,
        ..TrackTransitionSettings::default()
    };
    // 100 ms stereo chunk ending exactly at the one-second track boundary.
    worker.processed_samples = vec![1.0; 8_000 / 10 * 2];

    worker.apply_fade_out(Duration::from_millis(1_000));

    assert!(worker.processed_samples[0] < 0.4);
    assert!(worker.processed_samples[worker.processed_samples.len() - 1] < 0.01);
}

#[test]
fn smooth_crossfade_does_not_boost_correlated_material() {
    let mixed = mix_crossfade_sample(0.8, 0.8, 0.5, 0.5);
    assert!((mixed - 0.8).abs() < 1.0e-6);

    let opposite = mix_crossfade_sample(0.8, -0.8, 0.5, 0.5);
    assert!(opposite.abs() < 1.0e-6);
}

#[test]
fn crossfade_completion_emits_transition_with_handoff_progress() {
    let (mut worker, _consumer, _command_tx, event_rx) = test_worker_with_events(8);
    let path = std::env::temp_dir().join(format!(
        "yinqidao-crossfade-transition-{}.wav",
        std::process::id()
    ));
    fs::write(&path, pcm_wav()).expect("write wav");
    worker
        .tracks
        .write()
        .unwrap()
        .insert(2, test_track(2, path.clone()));
    worker.queue = Arc::new(vec![1, 2]);
    worker.queue_index = 0;
    worker.current_track = Some(1);
    worker.state = PlaybackState::Playing;

    let decoder = DecoderStream::open(&path).expect("open next decoder");
    let mut crossfade = CrossfadeState::new(
        PreloadedTrack {
            track_id: 2,
            path: path.clone(),
            decoder,
            first_chunk: None,
            smart_cue: SmartCue::default(),
            use_smart_cue: false,
            max_smart_cue_ms: 0,
        },
        8_000,
        EqSettings::default(),
        SpatialSettings::default(),
        8_000,
    );
    // 0.5 s of the incoming track was already audible before the handoff.
    crossfade.next_frames_consumed = 4_000;
    worker.crossfade = Some(crossfade);

    let position = worker
        .complete_crossfade(0, false)
        .expect("crossfade completes");

    assert_eq!(worker.current_track, Some(2));
    assert_eq!(position.as_millis(), 500);
    let events: Vec<PlayerEvent> = event_rx.try_iter().collect();
    assert!(
        events.iter().any(
            |event| matches!(event, PlayerEvent::TrackTransitioned { track_id } if *track_id == 2)
        ),
        "engine-driven handoff must be reported separately from TrackEnded"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, PlayerEvent::TrackEnded)),
        "a crossfade handoff must not trigger the UI auto-next path"
    );
    let snapshot = worker.snapshot.read().unwrap().clone();
    assert_eq!(
        snapshot.current_track.as_ref().map(|track| track.id),
        Some(2)
    );
    assert_eq!(snapshot.position_ms, 500);

    let _ = fs::remove_file(&path);
}

#[test]
fn user_av3a_m4a_7_1_4_playback() {
    let path = std::path::Path::new(r"C:\Users\Administrator\Music\GAI周延 - 兰花草.m4a");
    if !path.exists() {
        return;
    }
    let demuxer = yinqidao_codec_avs3::Av3aIsoBmffDemuxer::open(path)
        .expect("open demuxer")
        .expect("av3a track present");
    let mut backend = crate::audio::avs3_backend::Av3aRustBackend::from_demuxer(demuxer)
        .expect("backend creation")
        .expect("valid audio track");
    assert_eq!(backend.channels(), 12);
    assert_eq!(backend.sample_rate(), 44_100);

    let mut samples = Vec::new();
    let mut frames = 0;
    while let Ok(true) = backend.next_chunk_into(&mut samples) {
        frames += 1;
        assert_eq!(samples.len(), 12 * 1024);
        if frames >= 20 {
            break;
        }
    }
    assert!(frames >= 20);
}

#[test]
fn transport_snapshot_hint_updates_repeat_and_shuffle_without_audio_thread() {
    let mut snapshot = PlayerSnapshot::default();
    apply_transport_snapshot_hint(&mut snapshot, &PlayerCommand::SetRepeat(RepeatMode::One));
    assert_eq!(snapshot.repeat, RepeatMode::One);
    apply_transport_snapshot_hint(&mut snapshot, &PlayerCommand::SetShuffle(true));
    assert!(snapshot.shuffle);
    apply_transport_snapshot_hint(&mut snapshot, &PlayerCommand::Pause);
    assert_eq!(snapshot.repeat, RepeatMode::One);
    assert!(snapshot.shuffle);
}

#[test]
fn paused_worker_publishes_repeat_and_shuffle_to_shared_snapshot() {
    let (mut worker, _consumer, command_queue, _flush, _paused) = test_worker(1_024);
    command_queue.push(
        PlayerCommand::SetRepeat(RepeatMode::One),
        can_coalesce_commands,
    );
    command_queue.push(PlayerCommand::SetShuffle(true), can_coalesce_commands);
    assert!(worker.handle_commands());
    let snapshot = worker.snapshot.read().expect("snapshot");
    assert_eq!(snapshot.repeat, RepeatMode::One);
    assert!(snapshot.shuffle);
}
