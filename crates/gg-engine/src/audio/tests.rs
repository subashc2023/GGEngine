use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use kira::Frame;
use kira::backend::mock::{MockBackend, MockBackendSettings};
use kira::sound::streaming::Decoder;
use kira::track::TrackPlaybackState;
use symphonia::core::audio::GenericAudioBufferRef;
use symphonia::core::codecs::CodecInfo;
use symphonia::core::codecs::audio::AudioDecoder;
use symphonia::core::codecs::audio::{AudioCodecParameters, FinalizeResult};
use symphonia::core::packet::PacketRef;

use super::decode::{Decoding, MAX_SOUND_FRAMES, decode_bytes};
use super::*;
use crate::Transform;
use crate::package::Files;
use gg_core::math::{Quat, Vec3};

/// A WAV file of `samples`, 16-bit mono at 48 kHz.
pub(crate) fn wav(samples: &[i16]) -> Vec<u8> {
    let data = u32::try_from(samples.len() * 2).expect("a short sound");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    // Format length; PCM, one channel; frames and bytes a second; bytes a frame, bits a sample.
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&[1, 0, 1, 0]);
    bytes.extend_from_slice(&48_000u32.to_le_bytes());
    bytes.extend_from_slice(&96_000u32.to_le_bytes());
    bytes.extend_from_slice(&[2, 0, 16, 0]);
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// A sound of `frames` frames of silence, decoded.
fn silence(frames: usize) -> StaticSoundData {
    let decoded = StaticSoundData::from_cursor(Cursor::new(wav(&vec![0; frames])));
    decoded.expect("a WAV decodes")
}

/// How a 2D game's camera hears `at`. The camera is 10 units above the origin, seeing 10 units
/// bottom to top of a view 20 across.
fn heard_above(at: Vec3) -> (f32, f32) {
    let camera = Viewpoint {
        position: DVec3::Z * 10.0,
        projection: Projection::Orthographic {
            height: 10.0,
            near: 0.1,
            far: 100.0,
        },
        ..Viewpoint::default()
    };
    let listener = Listener::new(&camera, [200, 100]).expect("a view that projects");
    let (panning, volume) = heard(Some(&listener), Some(at.as_dvec3()));
    (panning.0, volume.0)
}

/// Asserts `(pan, volume)` is `want`'s, to within rounding.
fn near((pan, volume): (f32, f32), (want_pan, want_volume): (f32, f32)) {
    let close = (pan - want_pan).abs() < 1e-5 && (volume - want_volume).abs() < 1e-3;
    assert!(
        close,
        "{pan} and {volume} dB, not {want_pan} and {want_volume} dB"
    );
}

/// In a view without perspective, a sound pans toward its side, halfway at the edge and no
/// further beyond.
///
/// It's at full volume inside the view, and fades to silence a view past the edges, across or
/// down. From nowhere, or before any view, it's centered at full volume. At a point that isn't a
/// number, it's silent.
#[test]
fn the_view_pans_and_fades_what_it_hears() {
    near(heard_above(Vec3::ZERO), (0.0, 0.0));
    near(heard_above(Vec3::new(10.0, 0.0, 0.0)), (PAN, 0.0));
    near(heard_above(Vec3::new(-5.0, 4.0, 0.0)), (-PAN / 2.0, 0.0));
    // Half a view's width past its right edge: half as loud, -6 dB.
    near(heard_above(Vec3::new(20.0, 0.0, 0.0)), (PAN, -6.0206));
    // A quarter of its height below its bottom edge.
    near(heard_above(Vec3::new(0.0, -7.5, 0.0)), (0.0, -2.4988));
    let silence = Decibels::SILENCE.0;
    near(heard_above(Vec3::new(-30.0, 0.0, 0.0)), (-PAN, silence));
    near(heard_above(Vec3::new(0.0, 0.0, f32::NAN)), (0.0, silence));
    let middle = (Panning::CENTER, Decibels::IDENTITY);
    assert_eq!(heard(None, Some(DVec3::X)), middle);
    let listener = Listener::View(Mat4::IDENTITY, DVec3::ZERO);
    assert_eq!(heard(Some(&listener), None), middle);
}

/// A camera with perspective hears by direction and distance.
///
/// A sound is at full volume within a unit, fading linearly in decibels to silence at 100 units
/// and past. Panning is three quarters of the way toward the side when the sound is straight out
/// to it. Panning is less as the sound is more before or behind, equal behind and before, and
/// turns with the camera. A point that isn't a number is silent.
#[test]
fn a_camera_with_perspective_hears_by_direction_and_distance() {
    // At (0, 2, 10), turned a quarter turn left: it looks along -X, its right along -Z.
    let camera = Viewpoint {
        position: DVec3::new(0.0, 2.0, 10.0),
        rotation: Quat::from_rotation_y(std::f32::consts::FRAC_PI_2),
        projection: Projection::Perspective {
            fov: std::f32::consts::FRAC_PI_2,
            near: 0.1,
        },
    };
    let listener = Listener::new(&camera, [160, 90]).expect("a camera that projects");
    let hear = |at: Vec3| {
        let (panning, volume) = heard(Some(&listener), Some(at.as_dvec3()));
        (panning.0, volume.0)
    };
    let silence = Decibels::SILENCE.0;
    // Half a unit before it, and behind it: full volume, centered.
    near(hear(Vec3::new(-0.5, 2.0, 10.0)), (0.0, 0.0));
    near(hear(Vec3::new(1.0, 2.0, 10.0)), (0.0, 0.0));
    // 34 units right, a third of the way to silence; 100 left.
    near(hear(Vec3::new(0.0, 2.0, -24.0)), (SIDE_PAN, silence / 3.0));
    near(hear(Vec3::new(0.0, 2.0, 110.0)), (-SIDE_PAN, silence));
    near(hear(Vec3::new(0.0, 2.0, 500.0)), (-SIDE_PAN, silence));
    // Half right, before and behind alike: 1/√2 of the way.
    let half = SIDE_PAN * std::f32::consts::FRAC_1_SQRT_2;
    let fading = |distance: f32| silence * (distance - 1.0) / 99.0;
    let before = hear(Vec3::new(-4.0, 2.0, 6.0));
    near(before, (half, fading(32f32.sqrt())));
    near(hear(Vec3::new(4.0, 2.0, 6.0)), before);
    // Straight above it: centered.
    near(hear(Vec3::new(0.0, 12.0, 10.0)), (0.0, fading(10.0)));
    let nan = heard(
        Some(&listener),
        Some(DVec3::new(f64::from(f32::NAN), 0.0, 0.0)),
    );
    assert_eq!(nan, (Panning::CENTER, Decibels::SILENCE));
}

/// 1,000 km from the origin, views with and without perspective hear what's near them as at the
/// origin. That holds even though `f32` would place each sound only to the nearest 6 cm.
#[test]
fn far_from_the_origin_what_hears_hears_as_at_it() {
    let far = DVec3::new(1.0e6 + 0.3, -2.0e6, 1.0e6 - 0.3);
    let perspective = Projection::Perspective {
        fov: std::f32::consts::FRAC_PI_2,
        near: 0.1,
    };
    let flat = Projection::Orthographic {
        height: 10.0,
        near: 0.1,
        far: 100.0,
    };
    for projection in [perspective, flat] {
        let camera = Viewpoint {
            position: DVec3::new(0.0, 2.0, 10.0),
            rotation: Quat::from_rotation_y(0.4),
            projection,
        };
        let moved = Viewpoint {
            position: camera.position + far,
            ..camera
        };
        let listener = |camera| Listener::new(&camera, [160, 90]).expect("it projects");
        let [here, there] = [camera, moved].map(listener);
        // Not whole sixteenths from the camera, so `f32`'s rounding of each far position
        // doesn't cancel in their difference.
        for at in [
            DVec3::new(-4.03, 2.0, 6.01),
            DVec3::new(0.27, 2.51, -24.11),
            DVec3::new(3.07, 1.0, 10.53),
        ] {
            let (pan, volume) = heard(Some(&there), Some(at + far));
            let (want_pan, want_volume) = heard(Some(&here), Some(at));
            near((pan.0, volume.0), (want_pan.0, want_volume.0));
        }
    }
}

/// A sound on an entity follows it. Once the entity is despawned, the sound plays from where the
/// entity was last. A sound queued on a gone entity plays from nowhere.
#[test]
fn a_sound_on_an_entity_follows_it_and_plays_out_where_it_was_last() {
    let mut world = World::default();
    let at = |x| Transform {
        translation: DVec3::new(x, 2.0, 0.0),
        ..Transform::IDENTITY
    };
    let entity = world.spawn(at(1.0));
    let mut spot = Spot::new(Place::On(entity), &world);
    assert_eq!(spot.follow(&world), Some(DVec3::new(1.0, 2.0, 0.0)));
    *world.get_mut::<Transform>(entity).expect("alive") = at(3.0);
    assert_eq!(spot.follow(&world), Some(DVec3::new(3.0, 2.0, 0.0)));
    world.despawn(entity).expect("alive");
    assert_eq!(spot.follow(&world), Some(DVec3::new(3.0, 2.0, 0.0)));
    assert_eq!(spot.place(), Place::At(DVec3::new(3.0, 2.0, 0.0)));
    let gone = Spot::new(Place::On(entity), &world);
    assert_eq!(gone.place(), Place::Nowhere);
}

/// Playing a world's queued sounds empties the queue, even in a run that plays no sound. The
/// queue and its swap keep their memory, so queuing as many again allocates nothing.
#[test]
fn a_worlds_queue_empties_as_its_sounds_play() {
    let mut audio: Audio = Audio::default();
    let sound = audio.add("chime", silence(480));
    assert_eq!(audio.frames(sound), 480);
    let mut world = World::default();
    audio.play_queued(&mut world);
    for _ in 0..2 {
        world.play_sound(sound, Place::Nowhere);
        world.play_sound(sound, Place::At(DVec3::X));
        let queued: Vec<_> = world.sounds_queued().collect();
        let places = [Place::Nowhere, Place::At(DVec3::X)];
        assert_eq!(queued, places.map(|place| (sound, place)));
        audio.play_queued(&mut world);
        assert_eq!(world.sounds_queued().count(), 0);
    }
    let queue = world.resource::<Queue>().expect("the queue");
    assert!(queue.sounds.capacity() >= 2 && audio.queued.capacity() >= 2);
}

/// A sound queued by name plays as the sound added under that name.
///
/// A name no sound has plays nothing and is warned of once. A tick that rollback runs again plays
/// a named sound once.
#[test]
fn sounds_queued_by_name_play_as_the_sound_added_so() {
    let mut audio: Audio = Audio::default();
    let chime = audio.add("chime", silence(480));
    let mut world = World::default();
    for _ in 0..2 {
        world.play_named("chime".into(), Place::Nowhere, SoundOptions::default());
        world.play_named("nope".into(), Place::At(DVec3::X), SoundOptions::default());
        audio.play_queued(&mut world);
        let queue = world.resource::<Queue>().expect("the queue");
        assert_eq!(
            (queue.named().count(), world.sounds_queued().count()),
            (0, 0)
        );
    }
    assert_eq!(audio.unknown, [name_digest("nope")]);
    let mut played = Vec::new();
    for _ in 0..2 {
        world.play_named("chime".into(), Place::Nowhere, SoundOptions::default());
        audio.play_queued_again(&mut world, &mut played);
        assert_eq!(played, [chime]);
    }
}

/// Names no sound or music has warn once each, for the first 64 of each, and the run keeps a
/// digest of each, not its text. Each warning quotes the first 64 bytes of its name. So names a
/// mod makes up, long or many, can't fill the run's memory or its log as the ticks go by.
#[test]
fn names_no_sound_has_warn_for_the_first_64() {
    let mut audio: Audio = Audio::default();
    audio.add("chime", silence(480));
    let mut world = World::default();
    let logged = crate::testing::logged();
    let long = "x".repeat(1 << 16);
    for tick in 0..4 {
        for n in 0..100 {
            let name: Arc<str> = format!("{tick}.{n}{long}").into();
            world.play_named(Arc::clone(&name), Place::Nowhere, SoundOptions::default());
            world.play_music_named(Some(name), Duration::ZERO);
        }
        audio.play_queued(&mut world);
    }
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let warned = |code: &str| codes.iter().filter(|&logged| logged == code).count();
    assert_eq!(warned("audio.no_sound"), MOST_UNKNOWN);
    // The music a tick asks for last.
    assert_eq!(warned("audio.no_music"), 4);
    assert_eq!(audio.unknown.len(), MOST_UNKNOWN);
    assert_eq!(audio.unknown_music.len(), 4);
    // Names of 64 KiB, each quoted twice, would make each line 128 KiB.
    let largest = logged.bytes.try_iter().max().unwrap_or(0);
    assert!(largest < 1024, "a warning of {largest} bytes");
}

/// A name no sound or music has costs a digest of its length and its first 64 bytes, however long
/// it is. So a mod's play of a name of 48 MiB, which needs no grant, digests no more than a play of
/// a name of 100 bytes, each time it's queued, where a digest of the whole name took a tick of
/// 21 such plays most of a second.
#[test]
fn a_long_unknown_name_digests_no_more_than_a_short_one() {
    let mut audio: Audio = Audio::default();
    audio.add("chime", silence(480));
    let mut world = World::default();
    let mut digested = |name: &Arc<str>| {
        let before = DIGESTED.get();
        world.play_named(Arc::clone(name), Place::Nowhere, SoundOptions::default());
        world.play_music_named(Some(Arc::clone(name)), Duration::ZERO);
        audio.play_queued(&mut world);
        DIGESTED.get() - before
    };
    let [short, long] = ["y".repeat(100), "x".repeat(48 << 20)].map(Arc::<str>::from);
    let (short, long) = (digested(&short), digested(&long));
    assert!(short > 0, "a sound's and music's name each digested");
    assert!(long <= short, "{long} bytes of 48 MiB, {short} of 100");
}

/// A run without an output, such as headless, logs each sound and music it starts all the same.
/// So an agent sees what a game plays. Stopped, it starts none and logs none.
#[test]
fn a_run_without_output_logs_what_it_starts() {
    let mut audio: Audio = Audio::default();
    let sound = audio.add("chime", silence(480));
    let encoded = Encoded {
        bytes: Arc::from(wav(&[0; 480])),
        frames: 480,
    };
    let music = audio.add_music("theme", encoded);
    let world = World::default();
    let logged = crate::testing::logged();
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    audio.play_music(Some(music), Duration::ZERO);
    // Events without a code: `Sound started` and `Music started`.
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["", ""]);
    audio.follow(Playback::Stopped);
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    assert_eq!(
        logged.codes.try_iter().count(),
        0,
        "nothing starts, stopped"
    );
}

/// Plays of a sound of several takes, a sound file's variants, go round its takes in order, each
/// a slice of its frames. A run that doesn't play starts none, so moves on to none.
#[test]
fn plays_go_round_a_sounds_takes() {
    let mut audio = mocked();
    let sound = audio.add_takes("zap", silence(600), Box::new([100, 300, 600]));
    let world = World::default();
    let mut played = Vec::new();
    for _ in 0..4 {
        audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
        played.push(audio.sounds[0].next);
    }
    assert_eq!(played, [1, 2, 0, 1]);
    assert_eq!(audio.playing.len(), 4);
    audio.follow(Playback::Stopped);
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    assert_eq!(audio.sounds[0].next, 1);
    #[cfg(feature = "dev")]
    {
        audio.replace(sound, silence(480), Box::new([480]));
        assert_eq!((audio.sounds[0].next, audio.frames(sound)), (0, 480));
    }
}

/// A sound decodes to what kira's own decoding gives: frames, rate, settings and slice alike.
/// It covers the crate's test sounds, WAV and Ogg Vorbis. Ogg Vorbis's first packet decodes to no
/// frames.
#[test]
fn a_sound_decodes_as_kiras_decoding_of_it_does() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio");
    let files: Vec<_> = (std::fs::read_dir(&dir).expect("the test sounds"))
        .map(|entry| {
            let path = entry.expect("a sound's entry").path();
            let bytes = std::fs::read(&path).expect("a sound's file");
            (path, bytes)
        })
        .collect();
    assert!(files.len() >= 6, "{} test sounds", files.len());
    for (path, bytes) in files {
        let kiras = StaticSoundData::from_cursor(Cursor::new(bytes.clone()));
        let kiras = kiras.expect("kira decodes it");
        let decoded = decode_bytes("sound", &path, bytes, MAX_SOUND_FRAMES).expect("a sound");
        assert!(decoded.num_frames() > 0, "{}", path.display());
        assert!(decoded == kiras, "{} decodes otherwise", path.display());
    }
}

/// A sound that decodes to more frames than a sound holds is refused, naming the sound.
///
/// A sound of exactly that many frames isn't refused. The test uses a WAV of 2,000 frames, which
/// symphonia reads in packets of 1,152. So the second packet passes the most, 1,999.
#[test]
fn a_sound_longer_than_a_sound_holds_is_refused() {
    let path = Path::new("long.wav");
    let long = wav(&vec![0; 2_000]);
    let decoded = decode_bytes("long", path, long.clone(), 2_000).expect("as long as it holds");
    assert_eq!(decoded.num_frames(), 2_000);
    let error = decode_bytes("long", path, long, 1_999).expect_err("refused");
    assert_eq!(error.code(), "engine.bad_sound");
    let message = error.to_string();
    let why = "decodes to more than 1999 frames, the most a sound holds";
    let named = message.contains("\"long\"");
    assert!(named && message.contains(why), "{message}");
}

/// Ogg Vorbis seeked back to the start, as at a loop's end, decodes bit for bit as it did the
/// first time. It doesn't run on from before the seek, a block out of place.
#[test]
fn music_decodes_alike_after_seeking_back_as_a_loop_does() {
    let bytes = include_bytes!("../../tests/audio/tone.ogg");
    let mut stream = Stream::new(bytes.as_slice().into(), "tone").expect("Ogg Vorbis");
    assert_eq!((stream.decoding.rate, stream.frames), (48_000, 24_000));
    let mut passes = Vec::new();
    for _ in 0..2 {
        let start = stream.seek(0).expect("a seek to the start");
        // A packet may decode to no frames, like Vorbis's first. So read until the stream's frame
        // count is reached, as kira does.
        let mut frames = Vec::new();
        for _ in 0..1_000 {
            frames.extend(stream.decode().expect("a packet"));
            if frames.len() >= stream.frames {
                break;
            }
        }
        assert!(frames.len() >= 24_000, "{} frames", frames.len());
        frames.truncate(24_000);
        passes.push((start, frames));
    }
    assert!(passes[0] == passes[1], "the second pass decodes otherwise");
}

/// Music whose file states more frames than its packets decode plays silence to its stated end,
/// as kira asks for.
///
/// Without the silence, it would give kira's thread nothing and spin it. Seeked back, it plays
/// from the start again.
#[test]
fn music_shorter_than_it_says_plays_silence_to_its_end() {
    let bytes = include_bytes!("../../tests/audio/tone.ogg");
    let stream = Stream::new(bytes.as_slice().into(), "tone").expect("Ogg Vorbis");
    // 24,000 frames decode.
    let mut stream = Stream {
        frames: 30_000,
        ..stream
    };
    for _ in 0..2 {
        assert_eq!(stream.seek(0).expect("a seek to the start"), 0);
        let mut frames = Vec::new();
        for _ in 0..1_000 {
            frames.extend(stream.decode().expect("frames"));
            if frames.len() >= stream.frames {
                break;
            }
        }
        assert_eq!(frames.len(), 30_000);
        assert!(frames[..24_000].iter().any(|&frame| frame != Frame::ZERO));
        assert!(frames[24_000..].iter().all(|&frame| frame == Frame::ZERO));
        // At its end, still a frame, because kira would spin on none.
        assert_eq!(stream.decode().expect("silence").len(), 1);
    }
    assert!(stream.short, "warned");
}

/// A codec that wraps another and counts packets, but panics past the first packet. symphonia's
/// codecs can panic like that on a malformed packet.
struct Panicking(Box<dyn AudioDecoder>, Arc<AtomicU32>);

impl AudioDecoder for Panicking {
    fn reset(&mut self) {
        self.0.reset();
    }

    fn codec_info(&self) -> &CodecInfo {
        self.0.codec_info()
    }

    fn codec_params(&self) -> &AudioCodecParameters {
        self.0.codec_params()
    }

    fn decode_ref(
        &mut self,
        packet: &PacketRef<'_>,
    ) -> symphonia::core::errors::Result<GenericAudioBufferRef<'_>> {
        let decoded = self.1.fetch_add(1, Ordering::Relaxed);
        assert_eq!(decoded, 0, "a packet malformed past the first");
        self.0.decode_ref(packet)
    }

    fn finalize(&mut self) -> FinalizeResult {
        self.0.finalize()
    }

    fn last_decoded(&self) -> GenericAudioBufferRef<'_> {
        self.0.last_decoded()
    }
}

/// Music whose decoder panics past its first packet fails as a file that doesn't decode, on
/// kira's thread.
///
/// Reading checked the first packet. The play stops and says so, and the panic doesn't end the
/// thread. It then fails at once, without decoding again.
#[test]
fn music_whose_decoder_panics_as_it_plays_fails() {
    let bytes = include_bytes!("../../tests/audio/tone.ogg");
    let stream = Stream::new(bytes.as_slice().into(), "tone").expect("Ogg Vorbis");
    let decoded = Arc::new(AtomicU32::new(0));
    let codec = Box::new(Panicking(stream.decoding.codec, decoded.clone()));
    let decoding = Decoding {
        codec,
        ..stream.decoding
    };
    let mut stream = Stream { decoding, ..stream };
    stream.decode().expect("the first packet");
    let error = stream.decode().expect_err("the packet past it");
    assert!(error.to_string().contains("panicked"), "{error}");
    assert!(stream.decode().is_err() && stream.seek(0).is_err());
    assert_eq!(decoded.load(Ordering::Relaxed), 2, "decoded again");
}

/// The music last played plays until another or none.
///
/// Playing it again starts nothing, so a layer can say each frame what plays. Each bus starts at
/// full volume and keeps what a layer last set. Below 0 is silence. This also holds in a run that
/// plays no sound.
#[test]
fn music_plays_one_at_a_time_and_buses_keep_their_volumes() {
    let mut audio: Audio = Audio::default();
    let encoded = |frames| Encoded {
        bytes: Arc::from(wav(&vec![0; frames])),
        frames,
    };
    let [match_music, menu_music] = [encoded(480), encoded(960)].map(|music| {
        let music = audio.add_music("music", music);
        assert_eq!(audio.music_playing(), None);
        music
    });
    assert_eq!(audio.music_frames(menu_music), 960);
    let second = Duration::from_secs(1);
    audio.play_music(Some(match_music), second);
    audio.play_music(Some(match_music), Duration::ZERO);
    assert_eq!(audio.music_playing(), Some(match_music));
    audio.play_music(Some(menu_music), second);
    assert_eq!(audio.music_playing(), Some(menu_music));
    audio.play_music(None, second);
    assert_eq!(audio.music_playing(), None);
    assert_eq!(
        [Bus::Main, Bus::Music, Bus::Sounds].map(|bus| audio.volume(bus)),
        [1.0; 3]
    );
    audio.set_volume(Bus::Music, 0.25, second);
    audio.set_volume(Bus::Sounds, -1.0, second);
    assert_eq!(audio.volume(Bus::Music), 0.25);
    assert_eq!(audio.volume(Bus::Sounds), 0.0);
    assert_eq!(audio.volume(Bus::Main), 1.0);
}

/// Audio on kira's mock output, at 12,800 frames a second. It plays only as [`render`] renders
/// it. So 128 frames take 10 ms, kira's quickest fade.
fn mocked() -> Audio<MockBackend> {
    let volumes = [1.0; 3];
    let settings = AudioManagerSettings {
        backend_settings: MockBackendSettings {
            sample_rate: 12_800,
        },
        ..Mixer::settings(volumes)
    };
    let manager = AudioManager::new(settings).expect("a mock output");
    Audio {
        output: Output::Open(Box::new(Mixer::new(manager, volumes, 1.0))),
        ..Audio::default()
    }
}

/// Renders `audio`'s mock output for 30 ms, as its audio thread would. That's long enough for
/// commands to take hold, quickest fades to end and stopped plays to go.
fn render(audio: &mut Audio<MockBackend>) {
    let Output::Open(mixer) = &mut audio.output else {
        panic!("a mock output");
    };
    for _ in 0..3 {
        let backend = mixer.manager.backend_mut();
        backend.on_start_processing();
        backend.process();
    }
}

/// Plays on the music's track and the sounds', and whether each track is paused.
fn tracks(audio: &Audio<MockBackend>) -> [(usize, bool); 2] {
    let Output::Open(mixer) = &audio.output else {
        panic!("a mock output");
    };
    [&mixer.music, &mixer.sounds].map(|track| {
        (
            track.num_sounds(),
            track.state() == TrackPlaybackState::Paused,
        )
    })
}

/// An output that can't open is tried again each [`RETRY`]. Once open, it plays the layers' music,
/// paused while the run is.
#[test]
fn an_output_that_failed_to_open_is_tried_again_and_plays_the_music_once_open() {
    let mut audio = mocked();
    let Output::Open(mixer) = mem::replace(&mut audio.output, Output::Unopened) else {
        panic!("a mock output");
    };
    let music = audio.add_music(
        "theme",
        Encoded {
            bytes: Arc::from(wav(&vec![0; 4_800])),
            frames: 4_800,
        },
    );
    let now = Instant::now();
    audio.opened(Err("no device".to_owned()), now);
    assert!(matches!(audio.output, Output::Failed(due) if due == now + RETRY));
    audio.play_music(Some(music), Duration::ZERO);
    audio.follow(Playback::Paused);
    audio.opened(Err("no device yet".to_owned()), now + RETRY);
    assert!(matches!(audio.output, Output::Failed(due) if due == now + 2 * RETRY));
    audio.opened(Ok(*mixer), now + 2 * RETRY);
    render(&mut audio);
    assert_eq!(
        tracks(&audio),
        [(1, true), (0, true)],
        "paused, as the run is"
    );
}

/// What plays follows the run.
///
/// - Stopped, nothing starts, though the layers' music is still theirs.
/// - Playing, that music and sounds start.
/// - Paused, the tracks hold what plays and no sound starts.
/// - Stopped again, what plays stops, and the next play restarts the music from its start.
#[test]
fn what_plays_follows_the_run_as_it_plays_pauses_and_stops() {
    let mut audio = mocked();
    // A second long, a hundred renders.
    let sound = audio.add("chime", silence(48_000));
    let music = audio.add_music(
        "theme",
        Encoded {
            bytes: Arc::from(wav(&vec![0; 4_800])),
            frames: 4_800,
        },
    );
    let world = World::default();
    let sounds = |audio: &mut Audio<MockBackend>| {
        audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
        audio.play(sound, Place::At(DVec3::X), SoundOptions::default(), &world);
    };
    audio.follow(Playback::Stopped);
    audio.play_music(Some(music), Duration::from_secs(1));
    sounds(&mut audio);
    render(&mut audio);
    assert_eq!(tracks(&audio), [(0, false), (0, false)], "stopped");
    assert_eq!(audio.music_playing(), Some(music));
    audio.follow(Playback::Playing);
    sounds(&mut audio);
    render(&mut audio);
    assert_eq!(tracks(&audio), [(1, false), (2, false)], "played");
    audio.follow(Playback::Paused);
    sounds(&mut audio);
    render(&mut audio);
    assert_eq!(tracks(&audio), [(1, true), (2, true)], "paused");
    audio.follow(Playback::Playing);
    render(&mut audio);
    assert_eq!(tracks(&audio), [(1, false), (2, false)], "resumed");
    audio.follow(Playback::Stopped);
    render(&mut audio);
    assert_eq!(tracks(&audio), [(0, false), (0, false)], "stopped again");
    assert_eq!(audio.music_playing(), Some(music));
    audio.follow(Playback::Playing);
    render(&mut audio);
    assert_eq!(tracks(&audio), [(1, false), (0, false)], "played again");
    let Some((_, fade, Some(handle))) = &audio.now_playing else {
        panic!("the music plays");
    };
    assert_eq!(*fade, Duration::from_secs(1), "as the layer had it play");
    assert!(
        handle.position() < 0.1,
        "from its start: {} s",
        handle.position()
    );
}

/// A tick that rollback reruns plays only what its earlier runs didn't.
///
/// Each sound they played is skipped once, and extra plays are added to them. The queue empties
/// either way.
#[test]
fn a_tick_run_again_plays_only_the_sounds_its_runs_before_didnt() {
    let scratch = crate::dirs::tests::Scratch::new("sounds-again");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("chime.wav");
    std::fs::write(&path, wav(&[0; 480])).expect("a WAV");
    let mut cx = crate::Context::seeded(0);
    let [chime, bell] = ["chime", "bell"].map(|name| cx.add_sound(name, &path).expect("a sound"));
    let mut played = vec![chime];
    for queued in [[chime, chime, bell], [bell, chime, chime]] {
        for sound in queued {
            cx.world_mut().play_sound(sound, Place::Nowhere);
        }
        cx.play_queued_again(&mut played);
        assert_eq!(played, [chime, chime, bell]);
        assert_eq!(cx.world().sounds_queued().count(), 0);
    }
}

/// A music file reads, its frames counted. One that isn't music, holds no audio or is missing is
/// refused, naming the music and its file.
#[test]
fn music_reads_whole_and_refuses_what_isnt_any() {
    let scratch = crate::dirs::tests::Scratch::new("music-read");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let tone = scratch.0.join("tone.ogg");
    std::fs::write(&tone, include_bytes!("../../tests/audio/tone.ogg")).expect("a file");
    assert_eq!(
        read_music("tone", &tone, &Files::default())
            .expect("music")
            .frames,
        24_000
    );
    let empty = wav(&[]);
    let files = [
        ("noise.ogg", &b"OggS, but no more"[..], "doesn't decode"),
        ("empty.wav", &empty, "holds no audio"),
    ];
    for (file, bytes, why) in files {
        std::fs::write(scratch.0.join(file), bytes).expect("a file");
        let Err(error) = read_music("bad", &scratch.0.join(file), &Files::default()) else {
            panic!("{file} reads as music");
        };
        assert_eq!(error.code(), "engine.bad_music");
        let message = format!("{error:#}");
        assert!(message.contains(file) && message.contains(why), "{message}");
    }
    let Err(error) = read_music("none", &scratch.0.join("none.ogg"), &Files::default()) else {
        panic!("a file that isn't there reads as music");
    };
    assert_eq!(error.code(), "engine.bad_music");
}

/// Playing sounds give where they play from, leaving out those from nowhere. An entity's sound
/// follows it while it lives, and stays where it was after.
#[cfg(feature = "dev")]
#[test]
fn places_give_where_positional_sounds_play() {
    let mut audio = mocked();
    let sound = audio.add("chime", silence(48_000));
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    audio.play(sound, Place::At(DVec3::X), SoundOptions::default(), &world);
    audio.play(sound, Place::On(entity), SoundOptions::default(), &world);
    render(&mut audio);
    let places = |audio: &Audio<MockBackend>, world: &World| {
        let mut found = Vec::new();
        audio.places(world, &mut |entity, at| found.push((entity, at)));
        found
    };
    assert_eq!(
        places(&audio, &world),
        [(None, DVec3::X), (Some(entity), DVec3::ZERO)]
    );
    world
        .get_mut::<Transform>(entity)
        .expect("alive")
        .translation = DVec3::Y;
    assert_eq!(places(&audio, &world)[1], (Some(entity), DVec3::Y));
}

/// Music and volumes a tick queues apply once it has run, by handle or by name, and again alike
/// as rollback runs the tick again. A name no music has plays nothing, warning once.
#[test]
fn a_tick_queues_music_and_volumes_that_apply_once_it_has_run() {
    let mut audio: Audio = Audio::default();
    let encoded = Encoded {
        bytes: Arc::from(wav(&[0; 480])),
        frames: 480,
    };
    let theme = audio.add_music("theme", encoded);
    let mut world = World::default();
    world.play_music(Some(theme), Duration::ZERO);
    world.set_volume(Bus::Music, 0.5, Duration::from_secs(1));
    audio.play_queued(&mut world);
    assert_eq!(audio.music_playing(), Some(theme));
    assert_eq!(audio.volume(Bus::Music), 0.5);
    assert_eq!(audio.volume(Bus::Sounds), 1.0, "a bus no tick set");

    let logged = crate::testing::logged();
    for _ in 0..2 {
        world.play_music_named(Some("nope".into()), Duration::ZERO);
        audio.play_queued(&mut world);
    }
    assert_eq!(
        audio.music_playing(),
        Some(theme),
        "an unknown name plays nothing"
    );
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["audio.no_music"], "warned once");

    world.play_music_named(None, Duration::ZERO);
    audio.play_queued(&mut world);
    assert_eq!(audio.music_playing(), None, "nil is silence");
    world.play_music_named(Some("theme".into()), Duration::ZERO);
    world.set_volume(Bus::Main, 0.25, Duration::ZERO);
    audio.play_queued_again(&mut world, &mut Vec::new());
    assert_eq!(
        audio.music_playing(),
        Some(theme),
        "by name, as a tick runs again"
    );
    assert_eq!(audio.volume(Bus::Main), 0.25);
}

/// Sounds play at the world's time scale, times their own pitch, a sound playing as the scale
/// changes too.
///
/// Music isn't measured: kira decodes it on a thread of its own, so its position in a test
/// depends on that thread's pace.
#[test]
fn sounds_play_at_the_world_s_time_scale() {
    let mut audio = mocked();
    // A second long.
    let sound = audio.add("chime", silence(48_000));
    let mut world = World::default();
    world.set_time_scale(0.25);
    world.play_sound(sound, Place::Nowhere);
    let octave = SoundOptions {
        volume: 1.0,
        pitch: 2.0,
    };
    world.play_sound_with(sound, Place::Nowhere, octave);
    audio.play_queued(&mut world);
    // How far each sound moves in a render of 30 ms, after one render to start and settle.
    let moved = |audio: &mut Audio<MockBackend>| {
        let at = |audio: &Audio<MockBackend>| -> Vec<f64> {
            (audio.playing.iter())
                .map(|(handle, ..)| handle.position())
                .collect()
        };
        render(audio);
        let before = at(audio);
        render(audio);
        let after = at(audio);
        let moved = after
            .iter()
            .zip(before)
            .map(|(after, before)| after - before);
        moved.collect::<Vec<f64>>()
    };
    let near = |moved: Vec<f64>, expected: [f64; 2]| {
        let close =
            (moved.iter().zip(expected)).all(|(moved, expected)| (moved - expected).abs() < 1e-3);
        assert!(close && moved.len() == 2, "{moved:?} s, not {expected:?} s");
    };
    near(moved(&mut audio), [0.0075, 0.015]);
    world.set_time_scale(1.0);
    audio.play_queued(&mut world);
    near(moved(&mut audio), [0.03, 0.06]);
}

/// A play's own volume lowers what its place gives it, and silence stays silence.
#[test]
fn a_sound_s_own_volume_lowers_its_place_s() {
    let quieter = |heard: f32, own: f32| quieter(Decibels(heard), Decibels(own)).0;
    assert_eq!(quieter(-6.0, -6.0), -12.0);
    assert_eq!(quieter(0.0, 6.0), 6.0, "louder than the file");
    assert_eq!(
        quieter(-50.0, -20.0),
        Decibels::SILENCE.0,
        "floored at silence"
    );
    assert_eq!(quieter(Decibels::SILENCE.0, 20.0), Decibels::SILENCE.0);
    assert_eq!(decibels(SoundOptions::default().volume), Decibels::IDENTITY);
}

/// A sound queued with a pitch that isn't above 0 is refused as it's queued.
#[test]
#[should_panic(expected = "pitch")]
fn a_sound_queued_at_a_pitch_of_zero_is_refused() {
    let options = SoundOptions {
        volume: 1.0,
        pitch: 0.0,
    };
    World::default().play_sound_with(Sound(0), Place::Nowhere, options);
}

/// A sound listened to plays its span, from where the span starts, and ends with it. Looping, it
/// plays the span over, through the run stopping, until it's stopped.
#[cfg(feature = "dev")]
#[test]
fn a_sound_listened_to_plays_its_span_and_loops() {
    let mut audio = mocked();
    // A second long. Each render plays 30 ms.
    let sound = DecodedSound {
        data: silence(48_000),
        files: Vec::new(),
    };
    assert_eq!(audio.listening(), None);
    audio.listen(&sound, [0.5, 0.56], false);
    render(&mut audio);
    let at = audio.listening().expect("playing");
    assert!((0.5..0.56).contains(&at), "{at}");
    render(&mut audio);
    render(&mut audio);
    assert_eq!(audio.listening(), None, "ended with its span");
    audio.listen(&sound, [0.5, 0.56], true);
    audio.follow(Playback::Stopped);
    for _ in 0..5 {
        render(&mut audio);
        let at = audio.listening().expect("looping");
        assert!((0.5..0.56).contains(&at), "{at}");
    }
    audio.stop_listening();
    assert_eq!(audio.listening(), None);
}
