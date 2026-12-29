use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use kira::Frame;
use kira::backend::Renderer;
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

/// A 2D game's camera, 10 units above the origin, seeing 10 units bottom to top of a view 20
/// across.
fn above() -> Listener {
    let camera = Viewpoint {
        position: DVec3::Z * 10.0,
        projection: Projection::Orthographic {
            height: 10.0,
            near: 0.1,
            far: 100.0,
        },
        ..Viewpoint::default()
    };
    Listener::new(&camera, [200, 100]).expect("a view that projects")
}

/// How a 2D game's camera hears `at`, from [`above`].
fn heard_above(at: Vec3) -> (f32, f32) {
    let (panning, volume) = heard(Some(&above()), Some(at.as_dvec3()));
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
    assert_eq!(error.code(), "asset.bad_sound");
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
    assert_eq!(Bus::ALL.map(|bus| audio.volume(bus)), [1.0; 4]);
    audio.set_volume(Bus::Music, 0.25, second);
    audio.set_volume(Bus::Sounds, -1.0, second);
    assert_eq!(audio.volume(Bus::Music), 0.25);
    assert_eq!(audio.volume(Bus::Sounds), 0.0);
    assert_eq!(audio.volume(Bus::Main), 1.0);
    assert_eq!(
        Bus::ALL.map(|bus| audio.player_volume(bus)),
        [1.0; 4],
        "the player's are apart"
    );
    audio.set_player_volume(Bus::Music, 0.5, second);
    audio.set_player_volume(Bus::Interface, -1.0, second);
    let volumes = |bus| (audio.volume(bus), audio.player_volume(bus));
    assert_eq!(volumes(Bus::Music), (0.25, 0.5));
    assert_eq!(volumes(Bus::Interface), (1.0, 0.0));
}

/// Audio on kira's mock output, at 12,800 frames a second. It plays only as [`render`] renders
/// it. So 128 frames take 10 ms, kira's quickest fade.
fn mocked() -> Audio<MockBackend> {
    let settings = MockBackendSettings {
        sample_rate: 12_800,
    };
    let mixer = Mixer::new(settings, &Levels::default()).expect("a mock output");
    Audio {
        output: Output::Open(Box::new(mixer)),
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
    [&mixer.music, &mixer.sounds].map(|channel| {
        (
            channel.game.num_sounds(),
            channel.game.state() == TrackPlaybackState::Paused,
        )
    })
}

/// Has `audio`'s buses be as they should, as each frame does.
fn settle(audio: &mut Audio<MockBackend>) {
    let Output::Open(mixer) = &mut audio.output else {
        panic!("a mock output");
    };
    mixer.settle(audio.playback, audio.held, QUICKEST);
}

/// An output that opens after the layers' music plays it, paused while the run is. One that can't
/// be made leaves the run silent, its music still the layers'.
#[test]
fn an_output_plays_the_music_asked_for_before_it_opened() {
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
    audio.play_music(Some(music), Duration::ZERO);
    audio.follow(Playback::Paused);
    audio.opened(Ok(*mixer));
    render(&mut audio);
    assert_eq!(
        tracks(&audio),
        [(1, true), (0, true)],
        "paused, as the run is"
    );
    audio.opened(Err("no thread".to_owned()));
    assert!(matches!(audio.output, Output::Silent));
    assert_eq!(audio.music_playing(), Some(music));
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
        assert_eq!(error.code(), "asset.bad_music");
        let message = format!("{error:#}");
        assert!(message.contains(file) && message.contains(why), "{message}");
    }
    let Err(error) = read_music("none", &scratch.0.join("none.ogg"), &Files::default()) else {
        panic!("a file that isn't there reads as music");
    };
    assert_eq!(error.code(), "asset.bad_music");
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
/// plays the span over, through the run stopping, until it's stopped. A sound of no frames plays
/// nothing.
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
    let empty = DecodedSound {
        data: silence(0),
        files: Vec::new(),
    };
    for looping in [false, true] {
        audio.listen(&empty, [0.0, 0.0], looping);
        assert_eq!(audio.listening(), None);
    }
    audio.listen(&sound, [0.0, 1.0], true);
    audio.stop_listening();
    assert_eq!(audio.listening(), None);
}

/// Where each of `audio`'s sounds is, in seconds from its start.
fn positions(audio: &Audio<MockBackend>) -> Vec<f64> {
    (audio.playing.iter())
        .map(|(handle, ..)| handle.position())
        .collect()
}

/// The world's sounds held stay where they are and go on from there, as the music plays on. None
/// starts while they're held, from a tick or a layer, and none piles up to start after.
#[test]
fn sounds_held_go_on_from_where_they_were() {
    let mut audio = mocked();
    // A second long.
    let sound = audio.add("chime", silence(48_000));
    let encoded = Encoded {
        bytes: Arc::from(wav(&vec![0; 48_000])),
        frames: 48_000,
    };
    let music = audio.add_music("theme", encoded);
    let mut world = World::default();
    audio.play_music(Some(music), Duration::ZERO);
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    render(&mut audio);
    audio.hold_sounds(true);
    // The frame it's held in, before the audio thread reads of it, leaves its fade as it is.
    settle(&mut audio);
    // It fades over 80 ms, then stays.
    for _ in 0..4 {
        render(&mut audio);
    }
    let held = positions(&audio);
    assert!((0.09..0.15).contains(&held[0]), "{held:?} s");
    assert_eq!(tracks(&audio), [(1, false), (1, true)], "the music plays");
    world.play_sound(sound, Place::Nowhere);
    audio.play_queued(&mut world);
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    for _ in 0..10 {
        render(&mut audio);
        settle(&mut audio);
    }
    assert_eq!(positions(&audio), held, "still there, and none started");
    audio.hold_sounds(false);
    render(&mut audio);
    let after = positions(&audio);
    let moved = after[0] - held[0];
    // Positions are as of the last 10 ms asked for.
    assert!(after.len() == 1 && (moved - 0.02).abs() < 1e-3, "{moved} s");
    assert_eq!(tracks(&audio), [(1, false), (1, false)]);
}

/// A hold and the tool API's pause and stop compose, in any order: the world's sounds play once the
/// run plays and nothing holds them.
#[test]
fn a_hold_composes_with_the_run_s_pause_and_stop() {
    let mut audio = mocked();
    let sound = audio.add("chime", silence(48_000));
    let world = World::default();
    let play = |audio: &mut Audio<MockBackend>| {
        audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    };
    // Whether the music's bus, the sounds' and the interface's are paused, once settled.
    let paused = |audio: &mut Audio<MockBackend>| {
        for _ in 0..4 {
            render(audio);
        }
        let Output::Open(mixer) = &audio.output else {
            panic!("a mock output");
        };
        [&mixer.music, &mixer.sounds, &mixer.interface]
            .map(|channel| channel.game.state() == TrackPlaybackState::Paused)
    };
    play(&mut audio);
    // The hold ends under the pause.
    audio.hold_sounds(true);
    assert_eq!(paused(&mut audio), [false, true, false], "held");
    audio.follow(Playback::Paused);
    assert_eq!(paused(&mut audio), [true; 3], "held and paused");
    audio.hold_sounds(false);
    assert_eq!(paused(&mut audio), [true; 3], "let go, still paused");
    audio.follow(Playback::Playing);
    assert_eq!(paused(&mut audio), [false; 3], "played");
    // The pause ends under the hold.
    audio.follow(Playback::Paused);
    audio.hold_sounds(true);
    assert_eq!(paused(&mut audio), [true; 3], "paused and held");
    audio.follow(Playback::Playing);
    assert_eq!(paused(&mut audio), [false, true, false], "still held");
    assert_eq!(tracks(&audio)[1].0, 1, "the sound is still there");
    // A stop under the hold ends the sound held, and the hold outlasts it.
    audio.follow(Playback::Stopped);
    paused(&mut audio);
    assert_eq!(tracks(&audio)[1].0, 0, "stopped");
    audio.follow(Playback::Playing);
    play(&mut audio);
    assert_eq!(paused(&mut audio), [false, true, false], "held yet");
    assert_eq!(tracks(&audio)[1].0, 0, "none starts held");
    audio.hold_sounds(false);
    play(&mut audio);
    assert_eq!(paused(&mut audio), [false; 3]);
    assert_eq!(tracks(&audio)[1].0, 1, "played again");
    // Let go and held again before the audio thread reads either, which kira reads the other way
    // round: the next frame puts it right.
    audio.hold_sounds(true);
    paused(&mut audio);
    audio.hold_sounds(false);
    audio.hold_sounds(true);
    render(&mut audio);
    settle(&mut audio);
    assert_eq!(paused(&mut audio), [false, true, false], "held at last");
    // An output that opens under a hold takes it.
    let Output::Open(mixer) = mem::replace(&mut mocked().output, Output::Silent) else {
        panic!("a mock output");
    };
    audio.output = Output::Unopened;
    audio.opened(Ok(*mixer));
    assert_eq!(
        paused(&mut audio),
        [false, true, false],
        "held as it opened"
    );
}

/// Stopping the world's sounds ends those held before they're heard again, and leaves the
/// interface's and the music.
#[test]
fn the_world_s_sounds_stop_while_held_and_stay_ended() {
    let mut audio = mocked();
    // A second long.
    let sound = audio.add("chime", silence(48_000));
    let world = World::default();
    let options = SoundOptions::default();
    audio.play(sound, Place::Nowhere, options, &world);
    audio.play_interface(sound, options, &world);
    audio.hold_sounds(true);
    for _ in 0..4 {
        render(&mut audio);
    }
    audio.stop_sounds();
    assert_eq!(positions(&audio).len(), 1, "the interface's");
    audio.hold_sounds(false);
    for _ in 0..3 {
        render(&mut audio);
    }
    assert_eq!(tracks(&audio)[1], (0, false), "gone from the world's bus");
    assert_eq!(audio.playing[0].0.state(), PlaybackState::Playing);
}

/// How far the interface's last sound has played says when it's first heard, for a picture that
/// goes with it. It ends as it's stopped, and the world's sounds play on.
#[test]
fn the_interface_s_last_sound_says_how_far_it_is() {
    let mut audio = mocked();
    let world = World::default();
    let sound = audio.add("sting", silence(48_000));
    assert_eq!(audio.interface_at(), None);
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    assert_eq!(audio.interface_at(), None, "the world's");
    audio.play_interface(sound, SoundOptions::default(), &world);
    assert_eq!(audio.interface_at(), Some(0.0), "not heard yet");
    render(&mut audio);
    let first = audio.interface_at().expect("it plays");
    render(&mut audio);
    let moved = audio.interface_at().expect("it plays") - first;
    assert!((moved - 0.03).abs() < 1e-3, "{moved} s, not 0.03 s");
    audio.stop_interface(Duration::ZERO);
    render(&mut audio);
    assert_eq!(audio.interface_at(), None, "it ended");
    let at = positions(&audio)[0];
    render(&mut audio);
    assert!(positions(&audio)[0] > at, "the world's plays on");
}

/// The interface's sounds play at their own rate, whatever the world's time scale, and while its
/// sounds are held. The run's pause holds them, and its stop ends them.
#[test]
fn the_interface_s_sounds_ignore_the_time_scale_and_the_hold() {
    let mut audio = mocked();
    // A second long.
    let sound = audio.add("chime", silence(48_000));
    let mut world = World::default();
    world.set_time_scale(0.25);
    audio.play_queued(&mut world);
    audio.hold_sounds(true);
    audio.play_interface(sound, SoundOptions::default(), &world);
    let octave = SoundOptions {
        volume: 1.0,
        pitch: 2.0,
    };
    audio.play_interface(sound, octave, &world);
    render(&mut audio);
    let before = positions(&audio);
    render(&mut audio);
    let after = positions(&audio);
    for ((before, after), expected) in before.iter().zip(&after).zip([0.03, 0.06]) {
        let moved = after - before;
        assert!(
            (moved - expected).abs() < 1e-3,
            "{moved} s, not {expected} s"
        );
    }
    assert_eq!(after.len(), 2);
    audio.follow(Playback::Paused);
    audio.play_interface(sound, SoundOptions::default(), &world);
    render(&mut audio);
    let paused = positions(&audio);
    render(&mut audio);
    assert_eq!(positions(&audio), paused, "paused, and none started");
    audio.follow(Playback::Stopped);
    audio.follow(Playback::Playing);
    render(&mut audio);
    assert_eq!(positions(&audio).len(), 0, "stopped");
}

/// A backend that gives what it plays, at 48 kHz, which kira's mock keeps to itself.
struct Tape(Option<Renderer>);

impl Backend for Tape {
    type Settings = ();
    type Error = ();

    fn setup((): (), _: usize) -> Result<(Self, u32), ()> {
        Ok((Self(None), 48_000))
    }

    fn start(&mut self, renderer: Renderer) -> Result<(), ()> {
        self.0 = Some(renderer);
        Ok(())
    }
}

impl Tape {
    /// What it plays in the next `seconds`, its left side and its right.
    fn played(&mut self, seconds: f32) -> [Vec<f32>; 2] {
        let renderer = self.0.as_mut().expect("started");
        let mut samples = [Vec::new(), Vec::new()];
        // As an output asks for them, 480 frames at a time.
        for _ in 0..(seconds * 100.0).round() as usize {
            let mut asked = [0.0; 960];
            renderer.on_start_processing();
            renderer.process(&mut asked, 2);
            for (side, samples) in samples.iter_mut().enumerate() {
                samples.extend(asked.iter().skip(side).step_by(2));
            }
        }
        samples
    }
}

/// Audio whose output [`played`] gives.
fn taped() -> Audio<Tape> {
    let mixer = Mixer::new((), &Levels::default()).expect("a tape");
    Audio {
        output: Output::Open(Box::new(mixer)),
        ..Audio::default()
    }
}

/// What `audio` plays in the next `seconds`, its left side.
fn played(audio: &mut Audio<Tape>, seconds: f32) -> Vec<f32> {
    let [left, _] = both_played(audio, seconds);
    left
}

/// What `audio` plays in the next `seconds`, its left side and its right.
fn both_played(audio: &mut Audio<Tape>, seconds: f32) -> [Vec<f32>; 2] {
    let Output::Open(mixer) = &mut audio.output else {
        panic!("a tape");
    };
    mixer.manager.backend_mut().played(seconds)
}

/// A sound of `seconds` at 48 kHz, whose frame at each second `sample` gives.
fn sampled(seconds: f32, sample: impl Fn(f32) -> f32) -> StaticSoundData {
    let count = (seconds * 48_000.0) as usize;
    StaticSoundData {
        sample_rate: 48_000,
        frames: (0..count)
            .map(|at| Frame::from_mono(sample(at as f32 / 48_000.0)))
            .collect(),
        settings: Default::default(),
        slice: None,
    }
}

/// `seconds` of a sine at `hz`, at half of full scale.
fn sine(seconds: f32, hz: f32) -> StaticSoundData {
    use gg_core::math::libm::sinf;

    sampled(seconds, |at| {
        0.5 * sinf(std::f32::consts::TAU * (at * hz).fract())
    })
}

/// How loud `samples` are, in decibels from full scale.
fn rms(samples: &[f32]) -> f32 {
    let sum: f32 = samples.iter().map(|sample| sample * sample).sum();
    10.0 * log10f((sum / samples.len() as f32).max(1e-12))
}

/// A run that sets no volume, hold or muffling plays a sound bit for bit as kira alone plays it,
/// the limiter's 2 ms later. So it does again once muffled and let go.
#[test]
fn what_nothing_changes_plays_as_it_is() {
    let mut state = 1u32;
    let noise: Vec<f32> = (0..24_000)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as f32 / 65_536.0 - 0.5
        })
        .collect();
    let noise = sampled(0.5, |at| {
        noise[((at * 48_000.0).round() as usize).min(23_999)]
    });
    let mut alone = AudioManager::<Tape>::new(AudioManagerSettings::default()).expect("a tape");
    alone.play(noise.clone()).expect("played");
    let [alone, _] = alone.backend_mut().played(0.4);
    assert!(rms(&alone) > -20.0);
    let same = |heard: &[f32]| heard[96..] == alone[..alone.len() - 96];
    let mut audio = taped();
    let sound = audio.add("noise", noise);
    let world = World::default();
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    assert!(same(&played(&mut audio, 0.4)), "the mixer changes it");
    played(&mut audio, 0.2);
    audio.play_interface(sound, SoundOptions::default(), &world);
    assert!(
        same(&played(&mut audio, 0.4)),
        "the interface's bus changes it"
    );
    played(&mut audio, 0.2);
    audio.set_muffled(1.0, Duration::ZERO);
    played(&mut audio, 0.2);
    audio.set_muffled(0.0, Duration::from_millis(50));
    played(&mut audio, 0.2);
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    assert!(same(&played(&mut audio, 0.4)), "it's muffled for good");
}

/// Many loud sounds at once play under full scale, and so does a game that turns the main bus up.
/// One sound after them is as loud as ever.
#[test]
fn loud_sounds_at_once_dont_clip() {
    let mut audio = taped();
    let tone = audio.add("tone", sine(0.5, 220.0));
    let world = World::default();
    let play = |audio: &mut Audio<Tape>| {
        audio.play(tone, Place::Nowhere, SoundOptions::default(), &world);
    };
    let loudest = |audio: &mut Audio<Tape>| {
        let samples = played(audio, 0.6).into_iter();
        samples.map(f32::abs).fold(0.0, f32::max)
    };
    for _ in 0..20 {
        play(&mut audio);
    }
    let at_once = loudest(&mut audio);
    assert!((0.88..0.892).contains(&at_once), "20 at {at_once}");
    audio.set_volume(Bus::Main, 4.0, Duration::ZERO);
    play(&mut audio);
    let up = loudest(&mut audio);
    assert!((0.88..0.892).contains(&up), "one turned up at {up}");
    audio.set_volume(Bus::Main, 1.0, Duration::ZERO);
    played(&mut audio, 1.5);
    play(&mut audio);
    let one = loudest(&mut audio);
    assert!((one - 0.5).abs() < 1e-3, "one at {one}");
}

/// A bus is heard at the game's volume and the player's, and each fades over its own time,
/// evenly in decibels. It's so on the main bus, the sounds' and the interface's.
#[test]
fn the_game_s_and_the_player_s_volumes_multiply_and_fade_apart() {
    for bus in [Bus::Main, Bus::Sounds, Bus::Interface] {
        let mut audio = taped();
        let flat = audio.add("flat", sampled(3.0, |_| 0.8));
        let world = World::default();
        let options = SoundOptions::default();
        if bus == Bus::Interface {
            audio.play_interface(flat, options, &world);
        } else {
            audio.play(flat, Place::Nowhere, options, &world);
        }
        // The level now, over full scale's 0.8.
        let level = |audio: &mut Audio<Tape>, seconds: f32| {
            let samples = played(audio, seconds);
            20.0 * log10f(samples[samples.len() - 1] / 0.8)
        };
        let near = |level: f32, expected: f32| {
            let close = (level - expected).abs() < 0.05;
            assert!(close, "{bus:?} at {level} dB, not {expected} dB");
        };
        near(level(&mut audio, 0.1), 0.0);
        // Half the game's, about -6.02 dB, at once. A quarter of the player's, -20 dB, over a
        // second.
        audio.set_volume(bus, 0.5, Duration::ZERO);
        audio.set_player_volume(bus, 0.25, Duration::from_secs(1));
        near(level(&mut audio, 0.5), -6.02 - 10.0);
        // The game asks for another each frame, and the player's fade goes on.
        for _ in 0..25 {
            audio.set_volume(bus, 1.0, Duration::ZERO);
            level(&mut audio, 0.01);
        }
        near(level(&mut audio, 0.01), -15.2);
        near(level(&mut audio, 0.5), -20.0);
        audio.set_player_volume(bus, 0.0, Duration::ZERO);
        assert!(played(&mut audio, 0.1).ends_with(&[0.0; 480]), "silent");
        assert_eq!((audio.volume(bus), audio.player_volume(bus)), (1.0, 0.0));
    }
}

/// The player's volume of the sounds' bus fades while the sounds are held, so they go on at it. As
/// an effect on the paused track, it would only start to fade as they go on.
#[test]
fn the_player_s_volume_fades_while_the_sounds_are_held() {
    let mut audio = taped();
    let flat = audio.add("flat", sampled(3.0, |_| 0.8));
    let world = World::default();
    audio.play(flat, Place::Nowhere, SoundOptions::default(), &world);
    played(&mut audio, 0.1);
    audio.hold_sounds(true);
    played(&mut audio, 0.1);
    audio.set_player_volume(Bus::Sounds, 0.25, Duration::from_millis(200));
    assert_eq!(rms(&played(&mut audio, 0.3)), rms(&[0.0]), "held");
    audio.hold_sounds(false);
    let loudest = played(&mut audio, 0.3).into_iter().fold(0.0, f32::max);
    assert!((loudest - 0.08).abs() < 1e-3, "{loudest}, not 0.08");
}

/// A sample of each bus is as loud as the player has that bus and the main one, whatever the game's
/// volumes, and while the sounds are held. Music that plays is its own.
#[test]
fn a_sample_is_as_loud_as_the_player_has_its_bus() {
    let mut audio = taped();
    let flat = audio.add("flat", sampled(0.1, |_| 0.8));
    audio.set_volume(Bus::Sounds, 0.0, Duration::ZERO);
    audio.hold_sounds(true);
    let volumes = [
        (Bus::Main, 0.5, -10.0),
        (Bus::Music, 0.25, -20.0),
        (Bus::Sounds, 0.5, -10.0),
        (Bus::Interface, 0.75, -4.15),
    ];
    for (bus, volume, _) in volumes {
        audio.set_player_volume(bus, volume, Duration::ZERO);
    }
    played(&mut audio, 0.1);
    for (bus, _, own) in volumes {
        audio.sample(flat, bus);
        let loudest = played(&mut audio, 0.3).into_iter().fold(0.0, f32::max);
        let heard = 20.0 * log10f(loudest / 0.8);
        let want = own + if bus == Bus::Main { 0.0 } else { -10.0 };
        assert!((heard - want).abs() < 0.05, "{bus:?}: {heard}, not {want}");
    }
    let encoded = Encoded {
        bytes: Arc::from(wav(&[0; 4_800])),
        frames: 4_800,
    };
    let music = audio.add_music("theme", encoded);
    audio.play_music(Some(music), Duration::ZERO);
    audio.sample(flat, Bus::Music);
    let loudest = played(&mut audio, 0.1).into_iter().fold(0.0, f32::max);
    assert_eq!(loudest, 0.0);
}

/// Muffled, the world's sounds keep their lows, 3 dB down, and lose their highs, and the
/// interface's are as they were. As it muffles, nothing gets louder.
#[test]
fn muffling_takes_the_highs_and_a_little_level() {
    let world = World::default();
    let level = |hz: f32, interface: bool| {
        let mut audio = taped();
        let sound = audio.add("tone", sine(2.0, hz));
        if interface {
            audio.play_interface(sound, SoundOptions::default(), &world);
        } else {
            audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
        }
        played(&mut audio, 0.1);
        let before = rms(&played(&mut audio, 0.2));
        audio.set_muffled(1.0, Duration::from_millis(300));
        // Each 10 ms, as it muffles.
        for _ in 0..40 {
            let now = rms(&played(&mut audio, 0.01));
            assert!(
                now < before + 0.1,
                "{hz} Hz rises from {before} to {now} dB"
            );
        }
        rms(&played(&mut audio, 0.2)) - before
    };
    let low = level(100.0, false);
    assert!((low + 3.0).abs() < 0.1, "100 Hz at {low} dB");
    // Two octaves over 600 Hz, at 12 dB an octave.
    let mid = level(2_400.0, false);
    assert!((-28.5..-26.0).contains(&mid), "2,400 Hz at {mid} dB");
    let high = level(8_000.0, false);
    assert!(high < -45.0, "8 kHz at {high} dB");
    assert!(level(8_000.0, true).abs() < 0.01, "the interface's too");
}

/// In mono, a sound of one side is heard alike on both, at half its amplitude. Let go, it's where
/// it was again. Neither clicks.
#[test]
fn mono_plays_both_sides_alike() {
    let world = World::default();
    let mut audio = taped();
    let mut data = sine(4.0, 440.0);
    let left = data.frames.iter().map(|frame| Frame::new(frame.left, 0.0));
    data.frames = left.collect();
    let sound = audio.add("left", data);
    audio.play(sound, Place::Nowhere, SoundOptions::default(), &world);
    let levels = |audio: &mut Audio<Tape>| both_played(audio, 0.2).map(|side| rms(&side));
    let [before, silent] = levels(&mut audio);
    assert!(silent < -100.0, "{silent} dB on the right");
    audio.set_mono(true);
    let [_, comes] = both_played(&mut audio, 0.06);
    let jumps = comes.windows(2).map(|pair| (pair[1] - pair[0]).abs());
    assert!(jumps.fold(0.0, f32::max) < 0.05, "it clicks");
    let [left, right] = levels(&mut audio);
    assert!((left - right).abs() < 0.01, "{left} and {right} dB");
    assert!(
        (left - before + 6.02).abs() < 0.1,
        "{before} dB became {left}"
    );
    audio.set_mono(false);
    both_played(&mut audio, 0.06);
    let [after, silent] = levels(&mut audio);
    assert!((after - before).abs() < 0.1 && silent < -100.0);
}

/// An interlude plays on as the game asks for its own music, or silence, each frame, from its layer
/// or its ticks. The game's last wish comes back after it, from its start.
#[test]
fn an_interlude_plays_in_place_of_the_game_s_music() {
    let mut audio = mocked();
    let mut add = |name: &str| {
        let encoded = Encoded {
            bytes: Arc::from(wav(&vec![0; 48_000])),
            frames: 48_000,
        };
        audio.add_music(name, encoded)
    };
    let [title, theme, boss] = ["title", "theme", "boss"].map(&mut add);
    let mut world = World::default();
    let logged = crate::testing::logged();
    // Each music started logs an event without a code.
    let started = || logged.codes.try_iter().filter(String::is_empty).count();
    audio.play_music(Some(theme), Duration::ZERO);
    render(&mut audio);
    assert_eq!((started(), tracks(&audio)[0].0), (1, 1), "the game's");
    for frame in 0..40 {
        audio.set_interlude(Some(title), Duration::ZERO);
        // The game's layer asks for silence, then for its theme, and its ticks for the boss's.
        let asked = [None, Some(theme)][frame % 2];
        audio.play_music(asked, Duration::ZERO);
        assert_eq!(audio.music_playing(), asked, "the game's wish");
        world.play_music(Some(boss), Duration::ZERO);
        audio.play_queued(&mut world);
        assert_eq!(audio.music_playing(), Some(boss), "its last wish");
        render(&mut audio);
        assert_eq!(tracks(&audio)[0].0, 1, "one music plays");
    }
    assert_eq!(started(), 1, "the interlude, once");
    // It pauses and stops as music does, and comes back as the run plays.
    audio.follow(Playback::Paused);
    render(&mut audio);
    assert_eq!(tracks(&audio)[0], (1, true), "paused");
    audio.follow(Playback::Stopped);
    render(&mut audio);
    assert_eq!(tracks(&audio)[0], (0, false), "stopped");
    audio.follow(Playback::Playing);
    render(&mut audio);
    assert!(matches!(&audio.interlude, Some((music, _, Some(_))) if *music == title));
    assert_eq!((started(), tracks(&audio)[0].0), (1, 1), "played again");
    audio.set_interlude(None, Duration::ZERO);
    audio.set_interlude(None, Duration::ZERO);
    render(&mut audio);
    let Some((music, _, Some(handle))) = &audio.now_playing else {
        panic!("the game's music plays");
    };
    assert!(*music == boss && handle.position() < 0.1, "from its start");
    assert_eq!((started(), tracks(&audio)[0].0), (1, 1), "the game's, once");
    // A game that asked for none gets silence back.
    audio.set_interlude(Some(title), Duration::ZERO);
    audio.play_music(None, Duration::ZERO);
    audio.set_interlude(None, Duration::ZERO);
    render(&mut audio);
    assert_eq!((started(), tracks(&audio)[0].0), (1, 0), "silence");
}

/// A sound of the engine's own plays by its handle alone: a script that names it gets the game's
/// sound of that name, or none.
#[test]
fn scripts_can_t_name_the_engine_s_sounds() {
    let scratch = crate::dirs::tests::Scratch::new("sounds-engine");
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("move.wav");
    std::fs::write(&path, wav(&[0; 480])).expect("a WAV");
    let mut cx = crate::Context::seeded(0);
    let own = cx.add_own_sound(&own::MOVE);
    let play = |cx: &mut crate::Context, played: &mut Vec<Sound>| {
        let options = SoundOptions::default();
        (cx.world_mut()).play_named("move".into(), Place::Nowhere, options);
        cx.play_queued_again(played);
    };
    let mut played = Vec::new();
    play(&mut cx, &mut played);
    assert_eq!(played, [], "no sound of the game's is named so");
    let games = cx.add_sound("move", &path).expect("a sound");
    play(&mut cx, &mut played);
    assert_eq!(played, [games]);
    assert_ne!(own, games);
    cx.play_interface_sound(own, SoundOptions::default());
}

/// The interface's sounds render as they should: none silent, clipped or off its center, each
/// starting and ending at silence, within its length. Those heard most are the quietest, and no
/// two of their takes are alike.
#[test]
fn the_interface_s_sounds_render_within_their_levels_and_lengths() {
    // Each with its takes and its longest, in seconds.
    let sounds = [
        ("move", 6, 0.05),
        ("change", 5, 0.06),
        ("confirm", 1, 0.6),
        ("back", 1, 0.5),
        ("deny", 1, 0.4),
        ("open", 1, 0.7),
        ("close", 1, 0.6),
        ("start", 1, 2.0),
        ("sting", 1, 2.8),
    ];
    // Each sound's energy: over its takes, its loudest.
    assert_eq!(sounds.len(), own::ALL.len(), "every sound is here");
    let energies = sounds.map(|(name, count, longest)| {
        let own = own::ALL.into_iter().find(|own| own.name == name);
        let sound = own.expect("a sound of the engine's").rendered();
        assert_eq!(sound.takes.len(), count, "{name}'s takes");
        let mut start = 0;
        let mut takes: Vec<&[Frame]> = Vec::new();
        for &end in &sound.takes {
            takes.push(&sound.data.frames[start..end]);
            start = end;
        }
        let energy = takes.iter().enumerate().map(|(at, take)| {
            let what = format!("{name}'s take {at}");
            let seconds = take.len() as f32 / 48_000.0;
            assert!(seconds > 0.03 && seconds <= longest, "{what}: {seconds} s");
            assert!(!takes[..at].contains(take), "{what} is one before it");
            let mut energies = [0.0; 2];
            for (side, energy) in energies.iter_mut().enumerate() {
                let sample = |frame: &Frame| [frame.left, frame.right][side];
                let peak = take.iter().map(sample).map(f32::abs).fold(0.0, f32::max);
                assert!((0.08..0.5).contains(&peak), "{what} peaks at {peak}");
                let mean = take.iter().map(sample).sum::<f32>() / take.len() as f32;
                assert!(mean.abs() < 1e-3, "{what} is off center by {mean}");
                for end in [&take[0], &take[take.len() - 1]] {
                    assert!(sample(end).abs() < 1e-3, "{what} clicks");
                }
                *energy = take.iter().map(|frame| sample(frame) * sample(frame)).sum();
            }
            energies[0].max(energies[1])
        });
        energy.fold(0.0, f32::max)
    });
    let [focus, change, confirm, .., start, sting] = energies;
    for louder in &energies[1..] {
        assert!(focus < *louder, "the focus's step is the quietest");
    }
    // 10 dB.
    assert!(
        confirm > 10.0 * focus.max(change),
        "{confirm}, {focus}, {change}"
    );
    for quieter in &energies[..7] {
        assert!(start.min(sting) > *quieter);
    }
}

/// The sting's accent falls as the mark is whole: nothing before 0.9 s is as loud as the 100 ms
/// after it, by 4 dB.
#[test]
fn the_sting_lands_at_nine_tenths_of_a_second() {
    let sting = own::STING.rendered();
    let left: Vec<f32> = sting.data.frames.iter().map(|frame| frame.left).collect();
    let loud = |from: f32, to: f32| {
        let [from, to] = [from, to].map(|at| (at * 48_000.0) as usize);
        rms(&left[from..to])
    };
    assert!(loud(0.0, 0.05) < -50.0, "it starts from silence");
    let accent = loud(0.9, 1.0);
    for tenth in 0..9u8 {
        let at = f32::from(tenth) / 10.0;
        let before = loud(at, at + 0.09);
        assert!(before < accent - 4.0, "{before} dB at {at} s, {accent} dB");
    }
    assert!(loud(2.7, 2.8) < -50.0, "it ends in silence");
}

/// The loops that play: their entities, in order, and their sounds' names.
fn looping<B: Backend>(audio: &Audio<B>) -> Vec<(Entity, &str)> {
    let mut loops: Vec<_> = (audio.loops.iter())
        .map(|looping| {
            let name = &*audio.sounds[looping.sound.0 as usize].name;
            (looping.entity, name)
        })
        .collect();
    loops.sort_by_key(|(entity, _)| entity.to_bits());
    loops
}

/// An entity's loop starts with its component, is heard where the entity is, follows its volume,
/// pitch and sound, and ends with the component or the entity. It plays past the sound's end.
#[test]
fn a_loop_plays_while_its_entity_has_it() {
    let mut audio = taped();
    audio.add("hum", sampled(0.25, |_| 0.5));
    audio.add("buzz", sampled(0.25, |_| 0.25));
    audio.listener = Some(above());
    let mut world = World::default();
    let last = |audio: &mut Audio<Tape>, world: &World| {
        audio.follow_loops(world);
        let [left, right] = both_played(audio, 0.4);
        [left[left.len() - 1], right[right.len() - 1]]
    };
    assert_eq!(last(&mut audio, &world), [0.0; 2]);
    let entity = world.spawn((Transform::IDENTITY, SoundLoop::of("hum")));
    let near = |heard: [f32; 2], expected: [f32; 2]| {
        let off = (0..2).map(|side| (heard[side] - expected[side]).abs());
        assert!(
            off.fold(0.0, f32::max) < 2e-3,
            "{heard:?}, not {expected:?}"
        );
    };
    // Long after the sound's quarter of a second.
    for _ in 0..3 {
        near(last(&mut audio, &world), [0.5; 2]);
    }
    assert_eq!(looping(&audio), [(entity, "hum")]);
    let set = |world: &mut World, set: &dyn Fn(&mut SoundLoop)| {
        set(world.get_mut::<SoundLoop>(entity).expect("it has one"));
    };
    set(&mut world, &|looped| looped.volume = 0.5);
    near(last(&mut audio, &world), [0.25; 2]);
    set(&mut world, &|looped| looped.sound = "buzz".to_owned());
    near(last(&mut audio, &world), [0.125; 2]);
    assert_eq!(looping(&audio), [(entity, "buzz")]);
    // At the view's right edge, halfway to the right ear.
    (world.get_mut::<Transform>(entity).expect("alive")).translation = DVec3::X * 10.0;
    let [left, right] = last(&mut audio, &world);
    assert!(left < 0.1 && right > 0.15, "{left} and {right}");
    // Far out of hearing it ends, and it's back as it comes near.
    (world.get_mut::<Transform>(entity).expect("alive")).translation = DVec3::X * 900.0;
    assert_eq!(last(&mut audio, &world), [0.0; 2]);
    assert_eq!(looping(&audio), []);
    (world.get_mut::<Transform>(entity).expect("alive")).translation = DVec3::ZERO;
    near(last(&mut audio, &world), [0.125; 2]);
    // Without a place, it's as loud wherever the view looks.
    let wind = world.spawn(SoundLoop::of("hum"));
    near(last(&mut audio, &world), [0.625; 2]);
    world.despawn(wind).expect("it was there");
    near(last(&mut audio, &world), [0.125; 2]);
    world.remove::<SoundLoop>(entity).expect("it was there");
    assert_eq!(last(&mut audio, &world), [0.0; 2]);
    assert_eq!(looping(&audio), []);
}

/// A loop fades in and out over 150 ms, so it never clicks, and copies of one start apart.
#[test]
fn loops_fade_and_start_apart() {
    let mut audio = taped();
    audio.add("flat", sampled(1.0, |_| 0.4));
    let mut world = World::default();
    let entity = world.spawn(SoundLoop::of("flat"));
    audio.follow_loops(&world);
    let mut samples = played(&mut audio, 0.3);
    world.despawn(entity).expect("it was there");
    audio.follow_loops(&world);
    samples.extend(played(&mut audio, 0.3));
    let steps = samples.windows(2).map(|pair| (pair[1] - pair[0]).abs());
    let most = steps.fold(0.0, f32::max);
    assert!(most < 0.002, "a step of {most}");
    let loudest = samples.iter().copied().fold(0.0, f32::max);
    assert!((loudest - 0.4).abs() < 1e-3, "{loudest}");
    assert_eq!(samples[samples.len() - 1], 0.0);
    for _ in 0..8 {
        world.spawn(SoundLoop::of("flat"));
    }
    audio.follow_loops(&world);
    let mut starts = (audio.loops.iter())
        .map(|looping| looping.handle.as_ref().expect("it plays").position())
        .collect::<Vec<_>>();
    starts.sort_by(f64::total_cmp);
    let apart = starts.windows(2).map(|pair| pair[1] - pair[0]);
    assert!(apart.fold(1.0, f64::min) > 0.02, "{starts:?}");
}

/// Past 32 loops, the loudest play. One a little louder than one that plays doesn't take its place,
/// and one far louder does.
#[test]
fn the_loudest_32_loops_play() {
    let mut audio = mocked();
    audio.add("hum", silence(12_800));
    let mut world = World::default();
    let mut spawn = |volume: f32| {
        world.spawn(SoundLoop {
            volume,
            ..SoundLoop::of("hum")
        })
    };
    let quiet: Vec<Entity> = (0..40).map(|at| spawn(0.1 + at as f32 * 0.001)).collect();
    let loud: Vec<Entity> = (0..31).map(|_| spawn(0.5)).collect();
    audio.follow_loops(&world);
    render(&mut audio);
    let plays = |audio: &Audio<MockBackend>, entity: Entity| {
        let mut loops = audio.loops.iter();
        loops.any(|looping| looping.entity == entity)
    };
    assert_eq!(audio.loops.len(), 32);
    assert!(loud.iter().all(|&entity| plays(&audio, entity)));
    assert!(plays(&audio, quiet[39]));
    let set = |world: &mut World, volume| {
        let looped = world.get_mut::<SoundLoop>(quiet[0]);
        looped.expect("it has one").volume = volume;
    };
    set(&mut world, 0.16);
    audio.follow_loops(&world);
    assert!(plays(&audio, quiet[39]) && !plays(&audio, quiet[0]));
    set(&mut world, 0.3);
    audio.follow_loops(&world);
    assert!(plays(&audio, quiet[0]) && !plays(&audio, quiet[39]));
    assert_eq!(audio.loops.len(), 32);
}

/// Loops hold where they are while the world or the run does, and end as the run stops, to start
/// again as it plays. A scene that gives way while its loops are held ends them, and one that plays
/// keeps them.
#[test]
fn loops_hold_and_stop_with_the_run() {
    let mut audio = mocked();
    audio.add("hum", silence(128_000));
    let mut world = World::default();
    world.spawn(SoundLoop::of("hum"));
    let at = |audio: &Audio<MockBackend>| {
        let looping = audio.loops.first()?;
        Some(looping.handle.as_ref()?.position())
    };
    let step = |audio: &mut Audio<MockBackend>| {
        audio.follow_loops(&world);
        for _ in 0..4 {
            render(audio);
        }
        at(audio)
    };
    let started = step(&mut audio).expect("it plays");
    assert!(step(&mut audio).expect("it plays") > started);
    audio.hold_sounds(true);
    let held = step(&mut audio);
    assert_eq!(step(&mut audio), held, "held");
    audio.hold_sounds(false);
    assert!(step(&mut audio) > held, "let go");
    audio.follow(Playback::Paused);
    let paused = step(&mut audio);
    assert_eq!(step(&mut audio), paused, "paused");
    audio.follow(Playback::Stopped);
    assert_eq!(step(&mut audio), None, "stopped");
    audio.follow(Playback::Playing);
    assert!(step(&mut audio).is_some(), "played again");
    audio.stop_sounds();
    assert_eq!(audio.loops.len(), 1, "the world still has it");
    audio.hold_sounds(true);
    audio.stop_sounds();
    assert_eq!(audio.loops.len(), 0, "held as its scene gave way");
}

/// A run without an output follows the loops all the same, and logs them, so an agent sees what a
/// game plays. A loop of a name no sound has plays nothing, warning once. Values that aren't
/// numbers play none, or at the sound's own pitch.
#[test]
fn a_run_without_output_follows_its_loops() {
    let (mut audio, mut world) = (Audio::<MockBackend>::default(), World::default());
    audio.add("hum", silence(48_000));
    let hum = world.spawn(SoundLoop {
        pitch: f32::NAN,
        ..SoundLoop::of("hum")
    });
    world.spawn(SoundLoop::of("him"));
    world.spawn(SoundLoop::default());
    world.spawn(SoundLoop {
        volume: f32::NAN,
        ..SoundLoop::of("hum")
    });
    let logged = crate::testing::logged();
    for _ in 0..3 {
        audio.follow_loops(&world);
    }
    assert_eq!(looping(&audio), [(hum, "hum")]);
    // `Sound loop started` has no code.
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["audio.no_sound", ""]);
}

/// A sound file saved while its loop plays has the loop go on with the new sound.
#[cfg(feature = "dev")]
#[test]
fn a_loop_starts_again_as_its_sound_reloads() {
    let mut audio = taped();
    let sound = audio.add("hum", sampled(0.5, |_| 0.5));
    let mut world = World::default();
    world.spawn(SoundLoop::of("hum"));
    audio.follow_loops(&world);
    played(&mut audio, 0.3);
    audio.replace(sound, sampled(0.5, |_| 0.2), Box::new([24_000]));
    audio.follow_loops(&world);
    let samples = played(&mut audio, 0.4);
    assert!((samples[samples.len() - 1] - 0.2).abs() < 1e-3);
}
