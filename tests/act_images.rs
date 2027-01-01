//! **Pictures from a paired Act device** (`device_act_send.images`), from
//! outside the daemon (`docs/device-act-images.md`).
//!
//! A phone that holds Act and was accepted on a satellite may send up to three
//! pictures with a message. The primary decodes them only to check them (their
//! count, size, header and the signature over the digests of their bytes) and
//! forwards the frame once; the satellite checks everything again, stages each
//! picture as a private file and hands the paths to the session, which reads
//! them as it reads a picture pasted on the Mac.
//!
//! The rig is tests/act_send.rs's (`tests/support/act_images_world.rs`): a real
//! primary with a paired phone on Act, a real personal satellite with a fake
//! `claude` behind a focus that logs every stdin frame, and a hand-written
//! primary that hands a real satellite any `act` frame a real primary would
//! refuse to forward. The pictures are tiny real PNG and JPEG files built in the
//! support file, and the signed body (`nostromo-act-send-images/1 ...`) is
//! written out there from the contract, never asked of the daemon.
//!
//! Every refusal names the code the device is told and checks nothing reached
//! the session, no `received` line was written and no file was staged.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

include!("support/act_images_world.rs");

use nostromo::ipc::act::images::{
    ImageLimitsWire, MAX_EDGE_PX, MAX_IMAGES, MAX_IMAGE_BYTES, MAX_TOTAL_IMAGE_BYTES,
};
use nostromo::ipc::protocol::ClaudeLoginSession;
use nostromo::ipc::session_manager::{ResendOutcome, ResendTrigger};

const TAG: &str = "cody-1";

/// A world with an idle fake CLI behind `cody-1` on the satellite.
async fn world() -> (World, PathBuf) {
    let w = World::new(true).await;
    let fake = spawn_fake_session(&w.sat, TAG);
    open_registry(&w.sat, &[(TAG, "/code/blog")]);
    (w, fake)
}

/// Hold the session mid-turn with a typed message; the file that releases it.
async fn hold_turn(w: &World, local: &mut Conn, fake: &Path) -> PathBuf {
    let hold = w.sat.tmp.path().join(format!("hold-{}", fresh_action_id()));
    let before = user_frames(fake).len();
    local
        .send(&typed(TAG, &format!("hold HOLD:{}", hold.display())))
        .await;
    Rig::wait_until("the CLI to read the holding message", || {
        user_frames(fake).len() == before + 1
    })
    .await;
    hold
}

/// Nothing of a refused send reached the session, the satellite's log or its
/// picture directory.
fn nothing_reached(sat: &Sat, fake: Option<&Path>) {
    if let Some(fake) = fake {
        assert_eq!(
            user_frames(fake),
            Vec::<Value>::new(),
            "the CLI read a frame"
        );
    }
    assert_eq!(
        received_lines(&sat_log(sat)),
        vec![],
        "a refused send was recorded as received"
    );
    assert_eq!(staged(&images_dir_of(sat)), Vec::<PathBuf>::new());
}

/// `make` refused with `reason` by the primary (through the phone) and by a
/// satellite handed it directly.
async fn refused_on_both(
    w: &mut World,
    fw: &mut FakeWorld,
    what: &str,
    make: impl Fn(&Signer<'_>, u64) -> PicSend,
    reason: ActRefusal,
) {
    // Spaced past the message limit: a satellite judges a send's text and
    // focus after it has taken the message's place (executor steps 7 and 8).
    w.advance(Duration::from_secs(3));
    fw.advance_satellite(Duration::from_secs(3));
    let on_primary = make(&w.signer(), w.now_ms());
    assert_eq!(
        w.run_pics(&on_primary).await,
        refused(reason),
        "{what}: on the primary"
    );
    let at_satellite = make(&fw.signer(), fw.now_ms());
    assert_eq!(
        fw.run_pics(&at_satellite).await,
        refused(reason),
        "{what}: at the satellite"
    );
}

/// `send` with picture `i`'s `data` replaced by `data` as written.
fn with_data(mut send: PicSend, i: usize, data: String) -> PicSend {
    send.json["images"][i]["data"] = Value::String(data);
    send
}

fn the_activity_lines(path: &Path, id: &str) -> Vec<ActivityEntry> {
    entries_of(path)
        .into_iter()
        .filter(|e| e.action_id == id)
        .collect()
}

// ═════════════════════════════════════════════════════════════════════════════
// accepted: what the session reads
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn one_jpeg_with_text_reaches_the_session_as_a_text_block_then_its_exact_bytes() {
    let (mut w, fake) = world().await;
    let mut local = w.attach(TAG).await;
    w.app.watch_queue(TAG).await;
    let hold = hold_turn(&w, &mut local, &fake).await;

    let pic = Pic::jpeg("photo");
    let text = "what is wrong with this screen?";
    let send = w.pics_msg(TAG, text, std::slice::from_ref(&pic));
    let id = w.fire_pics(&send).await;
    assert_eq!(
        w.phone.until(&id, ActState::Queued).await,
        vec![(ActState::Received, None), (ActState::Queued, None)]
    );

    // The Mac's queue view shows the phone's message, with one picture.
    let queue = w
        .app
        .queue_until("the device entry", |e| {
            e.iter().any(|x| x.kind == QueueEntryKindWire::Device)
        })
        .await;
    let entry = queue
        .iter()
        .find(|x| x.kind == QueueEntryKindWire::Device)
        .unwrap();
    assert_eq!(entry.text, text);
    assert_eq!(entry.image_count, 1);
    assert_eq!(entry.device_name.as_deref(), Some(w.phone.name.as_str()));

    std::fs::write(&hold, "").unwrap();
    assert_eq!(w.phone.story(&id).await, vec![(ActState::Delivered, None)]);
    Rig::wait_until("the CLI to read the picture message", || {
        user_frames(&fake).len() == 2
    })
    .await;
    let frame = &user_frames(&fake)[1];
    assert_eq!(frame_block_types(frame), ["text", "image"]);
    assert_eq!(
        nostromo::ipc::stream_json::strip_nostromo_note(&frame_text(frame)),
        text
    );
    assert_eq!(
        frame_images(frame),
        vec![("image/jpeg".to_string(), pic.bytes.clone())],
        "the session reads exactly the bytes the phone sent"
    );
}

#[tokio::test]
async fn three_mixed_pictures_reach_the_session_in_one_frame_in_wire_order() {
    let (mut w, fake) = world().await;
    let pics = [
        Pic::new("image/png", "photo", png(2, 3)),
        Pic::new("image/jpeg", "app_screen", jpeg(64, 48)),
        Pic::new("image/png", "pasted", png(5, 1)),
    ];
    let send = w.pics_msg(TAG, "three of them", &pics);
    assert_eq!(
        w.run_pics(&send).await,
        vec![(ActState::Received, None), (ActState::Delivered, None)]
    );
    Rig::wait_until("the CLI to read it", || user_frames(&fake).len() == 1).await;
    let frame = &user_frames(&fake)[0];
    assert_eq!(
        frame_block_types(frame),
        ["text", "image", "image", "image"]
    );
    assert_eq!(
        frame_images(frame),
        pics.iter()
            .map(|p| (p.media_type.to_string(), p.bytes.clone()))
            .collect::<Vec<_>>()
    );
    // Each was staged under the action's id, in order, with its type's extension.
    let names: Vec<String> = staged(&w.images_dir())
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            format!("{}-0.png", send.action_id),
            format!("{}-1.jpg", send.action_id),
            format!("{}-2.png", send.action_id),
        ]
    );
}

#[tokio::test]
async fn a_picture_only_message_says_image_attached_and_blank_text_is_malformed() {
    let (mut w, fake) = world().await;
    let mut fw = FakeWorld::new(true).await;
    let pic = Pic::png("photo");

    let send = w.pics_msg(TAG, "(image attached)", std::slice::from_ref(&pic));
    assert_eq!(
        w.run_pics(&send).await.last(),
        Some(&(ActState::Delivered, None))
    );
    Rig::wait_until("the CLI to read it", || user_frames(&fake).len() == 1).await;
    let frame = &user_frames(&fake)[0];
    assert_eq!(
        nostromo::ipc::stream_json::strip_nostromo_note(&frame_text(frame)),
        "(image attached)"
    );
    assert_eq!(frame_images(frame).len(), 1);

    // Pictures do not make blank text a message.
    w.advance(Duration::from_secs(3));
    for blank in ["", "   ", "\n\t"] {
        refused_on_both(
            &mut w,
            &mut fw,
            &format!("blank text {blank:?}"),
            |s, now| s.pics("sat", TAG, blank, std::slice::from_ref(&pic), now),
            ActRefusal::Malformed,
        )
        .await;
    }
    assert_eq!(user_frames(&fake).len(), 1);
    nothing_reached(&fw.sat, None);
}

#[tokio::test]
async fn the_note_names_the_device_and_what_each_picture_is() {
    let (mut w, fake) = world().await;
    let text = "this is what I see";
    let send = w.pics_msg(TAG, text, &[Pic::png("app_screen")]);
    assert_eq!(
        w.run_pics(&send).await.last(),
        Some(&(ActState::Delivered, None))
    );
    Rig::wait_until("the CLI to read it", || user_frames(&fake).len() == 1).await;
    assert_eq!(
        frame_text(&user_frames(&fake)[0]),
        format!(
            "<nostromo-note>Sent from iPhone \"Rivera iPhone\" (a paired device). It has a small \
             screen and no Mac-only controls. It attached 1 picture: a capture of the Nostromo \
             app's own screen on that iPhone.</nostromo-note>\n\n{text}"
        )
    );

    // A text-only message from the same phone has no third sentence: byte for
    // byte the line it had before pictures, and a plain string frame.
    w.advance(Duration::from_secs(3));
    let plain = w.send_msg(TAG, "and now just words");
    assert_eq!(
        w.run(&plain).await.last(),
        Some(&(ActState::Delivered, None))
    );
    Rig::wait_until("the CLI to read it", || user_frames(&fake).len() == 2).await;
    let frame = &user_frames(&fake)[1];
    assert!(frame["message"]["content"].is_string(), "{frame}");
    assert_eq!(
        frame_text(frame),
        "<nostromo-note>Sent from iPhone \"Rivera iPhone\" (a paired device). It has a small \
         screen and no Mac-only controls.</nostromo-note>\n\nand now just words"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// refused: count, size, readability, shape
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn four_pictures_are_too_many_images_on_the_primary_and_at_the_satellite() {
    let (mut w, fake) = world().await;
    let mut fw = FakeWorld::new(true).await;
    let four = vec![Pic::png("photo"); MAX_IMAGES + 1];
    refused_on_both(
        &mut w,
        &mut fw,
        "four pictures",
        |s, now| s.pics("sat", TAG, "four", &four, now),
        ActRefusal::TooManyImages,
    )
    .await;
    nothing_reached(&w.sat, Some(&fake));
    nothing_reached(&fw.sat, None);
    // Three is the limit, not a refusal.
    let three = w.pics_msg(TAG, "three", &vec![Pic::png("photo"); MAX_IMAGES]);
    assert_eq!(
        w.run_pics(&three).await.last(),
        Some(&(ActState::Delivered, None))
    );
}

#[tokio::test]
async fn pictures_over_a_byte_or_edge_limit_are_image_too_large() {
    let (mut w, fake) = world().await;
    let mut fw = FakeWorld::new(true).await;

    let one_over = Pic::new("image/png", "photo", padded(png(2, 3), MAX_IMAGE_BYTES + 1));
    refused_on_both(
        &mut w,
        &mut fw,
        "one picture one byte over",
        |s, now| s.pics("sat", TAG, "big", std::slice::from_ref(&one_over), now),
        ActRefusal::ImageTooLarge,
    )
    .await;

    // Judged on the length of the base64 before anything is decoded: a string
    // far over the bound that is not even base64 is too large, not unreadable.
    let small = Pic::png("photo");
    let not_base64 = "!".repeat((MAX_IMAGE_BYTES / 3 + 1) * 4 + 4096);
    refused_on_both(
        &mut w,
        &mut fw,
        "far over the bound, not base64",
        |s, now| {
            with_data(
                s.pics("sat", TAG, "big", std::slice::from_ref(&small), now),
                0,
                not_base64.clone(),
            )
        },
        ActRefusal::ImageTooLarge,
    )
    .await;

    // Each under a mebibyte, together over 1.5 MiB.
    let each = MAX_TOTAL_IMAGE_BYTES / 2 + 1;
    assert!(each < MAX_IMAGE_BYTES);
    let halves = [
        Pic::new("image/png", "photo", padded(png(2, 3), each)),
        Pic::new("image/jpeg", "photo", padded(jpeg(8, 8), each)),
    ];
    refused_on_both(
        &mut w,
        &mut fw,
        "the total over its limit",
        |s, now| s.pics("sat", TAG, "two big", &halves, now),
        ActRefusal::ImageTooLarge,
    )
    .await;

    // An edge over 2048 pixels, whichever edge and whichever type.
    for (what, pic) in [
        (
            "a PNG 2049 wide",
            Pic::new("image/png", "photo", png(MAX_EDGE_PX + 1, 10)),
        ),
        (
            "a PNG 2049 tall",
            Pic::new("image/png", "photo", png(10, MAX_EDGE_PX + 1)),
        ),
        (
            "a JPEG 2049 wide",
            Pic::new("image/jpeg", "photo", jpeg(MAX_EDGE_PX as u16 + 1, 10)),
        ),
    ] {
        refused_on_both(
            &mut w,
            &mut fw,
            what,
            |s, now| s.pics("sat", TAG, "wide", std::slice::from_ref(&pic), now),
            ActRefusal::ImageTooLarge,
        )
        .await;
    }
    nothing_reached(&w.sat, Some(&fake));
    nothing_reached(&fw.sat, None);
}

/// Right at the limits a send goes through: one picture of 1 MiB, two that
/// come to 1.5 MiB decoded, an edge of 2048 pixels. The decoded total is the
/// limit, whatever each picture's base64 padding adds to the string's length.
#[tokio::test]
async fn pictures_exactly_at_the_byte_and_edge_limits_go_through() {
    let (mut w, fake) = world().await;
    // Lengths that are multiples of three: no base64 padding at all.
    let even = [
        Pic::new(
            "image/png",
            "photo",
            padded(png(MAX_EDGE_PX, 1), MAX_IMAGE_BYTES - 1),
        ),
        Pic::new(
            "image/jpeg",
            "photo",
            padded(
                jpeg(1, MAX_EDGE_PX as u16),
                MAX_TOTAL_IMAGE_BYTES - MAX_IMAGE_BYTES + 1,
            ),
        ),
    ];
    assert_eq!(
        even.iter().map(|p| p.bytes.len()).sum::<usize>(),
        MAX_TOTAL_IMAGE_BYTES
    );
    let send = w.pics_msg(TAG, "at the limits, unpadded", &even);
    assert_eq!(
        w.run_pics(&send).await.last(),
        Some(&(ActState::Delivered, None)),
        "1.5 MiB in two pictures with no base64 padding"
    );
    // One picture of exactly 1 MiB (padded base64), and a second picture that
    // brings the decoded total to exactly 1.5 MiB.
    w.advance(Duration::from_secs(3));
    let padded_pair = [
        Pic::new(
            "image/png",
            "photo",
            padded(png(MAX_EDGE_PX, 1), MAX_IMAGE_BYTES),
        ),
        Pic::new(
            "image/jpeg",
            "photo",
            padded(
                jpeg(1, MAX_EDGE_PX as u16),
                MAX_TOTAL_IMAGE_BYTES - MAX_IMAGE_BYTES,
            ),
        ),
    ];
    assert_eq!(
        padded_pair.iter().map(|p| p.bytes.len()).sum::<usize>(),
        MAX_TOTAL_IMAGE_BYTES
    );
    let send = w.pics_msg(TAG, "at the limits, padded", &padded_pair);
    assert_eq!(
        w.run_pics(&send).await.last(),
        Some(&(ActState::Delivered, None)),
        "1.5 MiB decoded in two pictures whose base64 is padded"
    );
    Rig::wait_until("both reached the CLI", || user_frames(&fake).len() == 2).await;
}

#[tokio::test]
async fn bytes_that_are_not_base64_or_not_the_named_type_are_image_unreadable() {
    let (mut w, fake) = world().await;
    let mut fw = FakeWorld::new(true).await;
    let png_bytes = png(4, 4);
    let truncated_jpeg = jpeg(40, 30)[..20].to_vec(); // SOI and APP0: no SOF
    let cases: Vec<(&str, Pic, Option<String>)> = vec![
        (
            "not base64",
            Pic::png("photo"),
            Some("not base64!".to_string()),
        ),
        (
            "PNG bytes labelled image/jpeg",
            Pic::new("image/jpeg", "photo", png_bytes.clone()),
            None,
        ),
        (
            "JPEG bytes labelled image/png",
            Pic::new("image/png", "photo", jpeg(40, 30)),
            None,
        ),
        (
            "a JPEG cut off before its frame header",
            Pic::new("image/jpeg", "photo", truncated_jpeg),
            None,
        ),
        (
            "a GIF called a PNG",
            Pic::new("image/png", "photo", gif()),
            None,
        ),
        (
            "a GIF called a JPEG",
            Pic::new("image/jpeg", "photo", gif()),
            None,
        ),
    ];
    for (what, pic, raw) in &cases {
        refused_on_both(
            &mut w,
            &mut fw,
            what,
            |s, now| {
                let send = s.pics("sat", TAG, "look", std::slice::from_ref(pic), now);
                match raw {
                    Some(data) => with_data(send, 0, data.clone()),
                    None => send,
                }
            },
            ActRefusal::ImageUnreadable,
        )
        .await;
    }
    nothing_reached(&w.sat, Some(&fake));
    nothing_reached(&fw.sat, None);
}

#[tokio::test]
async fn a_media_type_or_source_outside_the_list_is_malformed() {
    let (mut w, fake) = world().await;
    let mut fw = FakeWorld::new(true).await;
    for (what, pic) in [
        ("image/webp", Pic::new("image/webp", "photo", png(2, 2))),
        ("image/gif", Pic::new("image/gif", "photo", gif())),
        ("source camera", Pic::new("image/png", "camera", png(2, 2))),
    ] {
        refused_on_both(
            &mut w,
            &mut fw,
            what,
            |s, now| s.pics("sat", TAG, "look", std::slice::from_ref(&pic), now),
            ActRefusal::Malformed,
        )
        .await;
    }
    nothing_reached(&w.sat, Some(&fake));
    nothing_reached(&fw.sat, None);
}

// ═════════════════════════════════════════════════════════════════════════════
// the signature covers the pictures
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_picture_changed_after_signing_or_a_kind_swapped_is_bad_proof() {
    let (mut w, fake) = world().await;
    let mut fw = FakeWorld::new(true).await;
    let signed = Pic::new("image/png", "photo", padded(png(3, 3), 400));
    let mut changed = signed.clone();
    changed.bytes[399] ^= 0x01;
    let text = "look at this";

    refused_on_both(
        &mut w,
        &mut fw,
        "one byte changed after signing",
        |s, now| {
            s.pics("sat", TAG, text, std::slice::from_ref(&signed), now)
                .with_pics(std::slice::from_ref(&changed))
        },
        ActRefusal::BadProof,
    )
    .await;
    // A text-only signature carried with pictures.
    refused_on_both(
        &mut w,
        &mut fw,
        "signed as send, sent with a picture",
        |s, now| {
            s.pics_signed_as(
                "sat",
                TAG,
                text,
                std::slice::from_ref(&signed),
                "send",
                text.as_bytes(),
                now,
            )
        },
        ActRefusal::BadProof,
    )
    .await;
    // A picture signature with the pictures taken off: a text-only send now.
    refused_on_both(
        &mut w,
        &mut fw,
        "signed as send_images, sent without its picture",
        |s, now| {
            s.pics("sat", TAG, text, std::slice::from_ref(&signed), now)
                .with_pics(&[])
        },
        ActRefusal::BadProof,
    )
    .await;
    // The digest is of the decoded bytes, not of the base64.
    refused_on_both(
        &mut w,
        &mut fw,
        "the digest of the base64 string",
        |s, now| {
            let mut wrong = signed.clone();
            wrong.bytes = signed.b64().into_bytes();
            let body = pictures_body(text, std::slice::from_ref(&wrong));
            s.pics_signed_as(
                "sat",
                TAG,
                text,
                std::slice::from_ref(&signed),
                "send_images",
                &body,
                now,
            )
        },
        ActRefusal::BadProof,
    )
    .await;
    nothing_reached(&w.sat, Some(&fake));
    nothing_reached(&fw.sat, None);

    // Signed as the contract says, the same picture goes through.
    let right = w.pics_msg(TAG, text, std::slice::from_ref(&signed));
    assert_eq!(
        w.run_pics(&right).await.last(),
        Some(&(ActState::Delivered, None))
    );
}

#[tokio::test]
async fn pictures_reordered_or_a_source_changed_after_signing_is_bad_proof() {
    let (mut w, fake) = world().await;
    let mut fw = FakeWorld::new(true).await;
    let a = Pic::new("image/png", "photo", png(2, 2));
    let b = Pic::new("image/jpeg", "photo", jpeg(16, 16));
    refused_on_both(
        &mut w,
        &mut fw,
        "reordered",
        |s, now| {
            s.pics("sat", TAG, "two", &[a.clone(), b.clone()], now)
                .with_pics(&[b.clone(), a.clone()])
        },
        ActRefusal::BadProof,
    )
    .await;
    let mut as_screen = a.clone();
    as_screen.source = "app_screen";
    refused_on_both(
        &mut w,
        &mut fw,
        "photo changed to app_screen",
        |s, now| {
            s.pics("sat", TAG, "one", std::slice::from_ref(&a), now)
                .with_pics(std::slice::from_ref(&as_screen))
        },
        ActRefusal::BadProof,
    )
    .await;
    // The media type is signed too (the same bytes said to be another type
    // would be unreadable first, so a PNG signed as a JPEG of the same bytes
    // is checked through its body: still not this signature).
    let mut said_jpeg = a.clone();
    said_jpeg.media_type = "image/jpeg";
    refused_on_both(
        &mut w,
        &mut fw,
        "signed with another media type",
        |s, now| {
            s.pics_signed_as(
                "sat",
                TAG,
                "one",
                std::slice::from_ref(&a),
                "send_images",
                &pictures_body("one", std::slice::from_ref(&said_jpeg)),
                now,
            )
        },
        ActRefusal::BadProof,
    )
    .await;
    nothing_reached(&w.sat, Some(&fake));
    nothing_reached(&fw.sat, None);
}

// ═════════════════════════════════════════════════════════════════════════════
// the byte allowance, resends, where pictures may go
// ═════════════════════════════════════════════════════════════════════════════

/// 1.5 MiB of pictures in one send: the most one message may carry (each
/// length a multiple of three, so the base64 carries no padding).
fn full_send() -> Vec<Pic> {
    let pics = vec![
        Pic::new("image/png", "photo", padded(png(2, 3), MAX_IMAGE_BYTES - 1)),
        Pic::new(
            "image/png",
            "pasted",
            padded(png(3, 2), MAX_TOTAL_IMAGE_BYTES - MAX_IMAGE_BYTES + 1),
        ),
    ];
    assert_eq!(
        pics.iter().map(|p| p.bytes.len()).sum::<usize>(),
        MAX_TOTAL_IMAGE_BYTES
    );
    pics
}

#[tokio::test]
async fn sends_over_six_mebibytes_in_a_minute_are_rate_limited_and_a_refusal_spends_nothing() {
    assert_eq!(4 * MAX_TOTAL_IMAGE_BYTES as u64, 6 * 1_048_576);
    // Through the primary. Sends at 0 s, then 30, 33 and 36 s: 6 MiB in the
    // minute. The fifth, at 39 s, would make 7.5.
    {
        let (mut w, fake) = world().await;
        let pics = full_send();
        for i in 0..4 {
            if i == 1 {
                w.advance(Duration::from_secs(30));
            } else if i > 1 {
                w.advance(Duration::from_secs(3));
            }
            let send = w.pics_msg(TAG, &format!("full {i}"), &pics);
            assert_eq!(
                w.run_pics(&send).await.last(),
                Some(&(ActState::Delivered, None)),
                "send {i}"
            );
        }
        w.advance(Duration::from_secs(3));
        let fifth = w.pics_msg(TAG, "one too many", &pics);
        assert_eq!(w.run_pics(&fifth).await, refused(ActRefusal::RateLimited));
        // A text-only message is not held back by the picture allowance.
        w.advance(Duration::from_secs(3));
        let words = w.send_msg(TAG, "just words");
        assert_eq!(
            w.run(&words).await.last(),
            Some(&(ActState::Delivered, None))
        );
        // 61 s after the first: only it has left the minute. Had the refused
        // fifth been counted, the minute would still hold 6 MiB.
        w.advance(Duration::from_secs(61 - 42));
        let sixth = w.pics_msg(TAG, "inside the allowance again", &pics);
        assert_eq!(
            w.run_pics(&sixth).await.last(),
            Some(&(ActState::Delivered, None))
        );
        Rig::wait_until("every delivered message to reach the CLI", || {
            user_frames(&fake).len() == 6
        })
        .await;
        let texts = user_texts(&fake);
        assert!(!texts.iter().any(|t| t == "one too many"), "{texts:?}");
        assert_eq!(
            received_lines(&sat_log(&w.sat))
                .iter()
                .filter(|e| e.action_id == fifth.action_id)
                .count(),
            0
        );
    }

    // A satellite handed the same sends straight keeps its own allowance.
    let mut fw = FakeWorld::with_session().await;
    let pics = full_send();
    for i in 0..4 {
        if i == 1 {
            fw.advance_satellite(Duration::from_secs(30));
        } else if i > 1 {
            fw.advance_satellite(Duration::from_secs(3));
        }
        let send = fw
            .signer()
            .pics("sat", TAG, &format!("full {i}"), &pics, fw.now_ms());
        assert_eq!(
            fw.run_pics(&send).await.last(),
            Some(&(ActState::Delivered, None)),
            "send {i} at the satellite"
        );
    }
    fw.advance_satellite(Duration::from_secs(3));
    let fifth = fw
        .signer()
        .pics("sat", TAG, "one too many", &pics, fw.now_ms());
    assert_eq!(fw.run_pics(&fifth).await, refused(ActRefusal::RateLimited));
    assert!(
        the_activity_lines(&sat_log(&fw.sat), &fifth.action_id)
            .iter()
            .all(|e| e.result == Some(ActState::Refused)),
        "the refused send was not received"
    );
    fw.advance_satellite(Duration::from_secs(61 - 39));
    let sixth = fw
        .signer()
        .pics("sat", TAG, "inside the allowance again", &pics, fw.now_ms());
    assert_eq!(
        fw.run_pics(&sixth).await.last(),
        Some(&(ActState::Delivered, None))
    );
}

#[tokio::test]
async fn the_same_envelope_sent_again_is_answered_with_its_state_and_written_once() {
    let (mut w, fake) = world().await;
    let pic = Pic::jpeg("photo");
    let send = w.pics_msg(TAG, "exactly once please", std::slice::from_ref(&pic));
    assert_eq!(
        w.run_pics(&send).await,
        vec![(ActState::Received, None), (ActState::Delivered, None)]
    );
    Rig::wait_until("the CLI to read it", || user_frames(&fake).len() == 1).await;

    // Not knowing it arrived, the phone sends the very same envelope again.
    w.phone.conn.send_text(send.text()).await;
    assert_eq!(
        w.phone.story(&send.action_id).await.last(),
        Some(&(ActState::Delivered, None)),
        "the recorded state, not a new action"
    );
    // The host takes actions one at a time: a barrier written after it shows
    // nothing else was.
    w.advance(Duration::from_secs(3));
    let barrier = w.send_msg(TAG, "barrier");
    assert_eq!(
        w.run(&barrier).await.last(),
        Some(&(ActState::Delivered, None))
    );
    Rig::wait_until("the barrier", || user_frames(&fake).len() == 2).await;
    assert_eq!(user_texts(&fake), ["exactly once please", "barrier"]);
    assert_eq!(staged(&w.images_dir()).len(), 1);
    assert_eq!(
        received_lines(&sat_log(&w.sat))
            .iter()
            .filter(|e| e.action_id == send.action_id)
            .count(),
        1
    );
}

#[tokio::test]
async fn a_work_satellite_is_never_sent_pictures_and_drops_any_it_is_handed() {
    let (mut w, _fake) = world().await;
    let mut work = raw_sat(&w.primary, "kobe", Egress::Work).await;
    let to_work = w.signer().pics(
        "kobe",
        TAG,
        "for the work Mac",
        &[Pic::png("photo")],
        w.now_ms(),
    );
    assert_eq!(
        w.run_pics(&to_work).await,
        refused(ActRefusal::EgressMetadata)
    );
    work.settle().await;
    assert!(
        !work.was_sent_an_act(),
        "a work satellite was sent an action: {:#?}",
        work.seen
    );

    // A work Mac handed one anyway drops it, counts it, answers nothing and
    // stages nothing.
    let fake = fake_primary().await;
    let sat = start(fake.url(), "tok", "kobe", Egress::Work, true);
    fake.wait_for("subscribe", |f| f["msg"]["type"] == "subscribe")
        .await;
    Rig::wait_until("the executor to exist", || {
        sat.server.act_executor().is_some()
    })
    .await;
    let exec = sat.server.act_executor().unwrap();
    let key = DeviceKey::new();
    let crafted = Signer::new(&key, "dev_x").pics(
        "kobe",
        TAG,
        "hello",
        &[Pic::png("app_screen")],
        real_now_ms(),
    );
    fake.send_raw(act_frame_json("dev_x", &crafted.json));
    Rig::wait_until("the work satellite to drop it", || exec.work_drops() == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.act_replies(), 0, "a work satellite answered an action");
    assert_eq!(raw_log(&sat_log(&sat)), "", "and logged nothing");
    assert_eq!(staged(&images_dir_of(&sat)), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_closed_focus_is_focus_closed_and_nothing_is_staged() {
    let mut w = World::new(true).await;
    let open = spawn_fake_session(&w.sat, "cody-1");
    let sensitive = spawn_fake_session(&w.sat, "cody-s");
    let phi = spawn_fake_session(&w.sat, "cody-phi");
    let off = spawn_fake_session(&w.sat, "cody-off");
    open_registry(
        &w.sat,
        &[
            ("cody-1", "/code/blog"),
            ("cody-s", "/code/blog"),
            ("cody-phi", "/code/admin-portal-x"),
            ("cody-off", "/code/blog"),
        ],
    );
    w.sat
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_tag("cody-s");
    w.app.set_gate("cody-off", false).await;
    let quiet_at = w.add_satellite("quiet", false).await;
    let closed = spawn_fake_session(&w.extras[quiet_at].sat, "cody-q");
    open_registry(&w.extras[quiet_at].sat, &[("cody-q", "/code/blog")]);

    for (host, tag) in [
        ("sat", "cody-s"),
        ("sat", "cody-phi"),
        ("sat", "cody-off"),
        ("quiet", "cody-q"),
    ] {
        w.advance(Duration::from_secs(3));
        let send = w.signer().pics(
            host,
            tag,
            "should not get in",
            &[Pic::png("photo")],
            w.now_ms(),
        );
        assert_eq!(
            w.run_pics(&send).await,
            refused(ActRefusal::FocusClosed),
            "{tag} on {host}"
        );
    }
    for fake in [&sensitive, &phi, &off, &closed] {
        assert_eq!(user_frames(fake), Vec::<Value>::new());
    }
    assert_eq!(staged(&w.images_dir()), Vec::<PathBuf>::new());
    assert_eq!(
        staged(&images_dir_of(&w.extras[quiet_at].sat)),
        Vec::<PathBuf>::new()
    );
    assert_eq!(received_lines(&sat_log(&w.sat)), vec![]);

    // The open focus on the same Mac takes it: the rig is sound.
    w.advance(Duration::from_secs(3));
    let ok = w.pics_msg("cody-1", "an ordinary focus", &[Pic::png("photo")]);
    assert_eq!(
        w.run_pics(&ok).await.last(),
        Some(&(ActState::Delivered, None))
    );
    Rig::wait_until("it to reach the CLI", || user_frames(&open).len() == 1).await;
}

// ═════════════════════════════════════════════════════════════════════════════
// staging on the hosting Mac
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_queued_pictures_file_is_private_and_a_stop_deletes_it() {
    use std::os::unix::fs::PermissionsExt;
    let (mut w, fake) = world().await;
    let mut local = w.attach(TAG).await;
    forget_attach_frames(&mut local).await;
    w.app.watch_queue(TAG).await;
    let hold = w.sat.tmp.path().join("hold");
    local
        .send(&typed(TAG, &format!("hold HOLD:{}", hold.display())))
        .await;
    let running = next_started(&mut local).await;

    let pic = Pic::jpeg("photo");
    let send = w.pics_msg(TAG, "queued behind the turn", std::slice::from_ref(&pic));
    let id = w.fire_pics(&send).await;
    w.phone.until(&id, ActState::Queued).await;

    let files = staged(&w.images_dir());
    assert_eq!(files, [w.images_dir().join(format!("{id}-0.jpg"))]);
    assert_eq!(std::fs::read(&files[0]).unwrap(), pic.bytes);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&files[0]), 0o600, "the file is the user's alone");
    assert_eq!(mode(&w.images_dir()), 0o700, "so is the directory");

    // The phone stops the turn: the queued message is dropped for good, and
    // its picture with it.
    let stop = w.stop_msg(TAG, Some(running.id.as_str()));
    assert_eq!(
        w.run(&stop).await,
        vec![(ActState::Received, None), (ActState::Stopped, None)]
    );
    assert_eq!(
        w.phone.story(&id).await,
        vec![(ActState::Refused, Some(ActRefusal::StoppedOnHost))]
    );
    assert_eq!(staged(&w.images_dir()), Vec::<PathBuf>::new());
    std::fs::write(&hold, "").unwrap();
    assert!(!user_texts(&fake)
        .iter()
        .any(|t| t == "queued behind the turn"));
}

/// The rig's switch returns only once the satellite has switched. The app is
/// re-sent the gates as they stood before each switch; a helper that matched
/// one of those leftovers returned before the satellite acted, and a device
/// message sent next raced the reopen and was refused `focus_closed` (a CI
/// flake under load, `docs/ci.md` "Known flakes").
#[tokio::test]
async fn the_rigs_switch_returns_only_once_the_satellite_has_switched() {
    let (mut w, _fake) = world().await;
    let slot = w.sat.server.hub_slot();
    let relay = slot.relay().expect("the satellite's relay");
    for open in [false, true, false, true] {
        w.app.set_gate(TAG, open).await;
        assert_eq!(
            relay.device_gate(TAG),
            open,
            "set_gate({open}) returned before the satellite switched"
        );
    }
}

#[tokio::test]
async fn switching_device_messages_off_or_ending_the_session_deletes_a_queued_picture() {
    let (mut w, fake) = world().await;
    let mut local = w.attach(TAG).await;
    let hold = hold_turn(&w, &mut local, &fake).await;

    let first = w.pics_msg(TAG, "dropped by the switch", &[Pic::png("photo")]);
    let first_id = w.fire_pics(&first).await;
    w.phone.until(&first_id, ActState::Queued).await;
    assert_eq!(staged(&w.images_dir()).len(), 1);
    w.app.set_gate(TAG, false).await;
    assert_eq!(
        w.phone.story(&first_id).await,
        vec![(ActState::Refused, Some(ActRefusal::StoppedOnHost))]
    );
    assert_eq!(staged(&w.images_dir()), Vec::<PathBuf>::new());

    w.app.set_gate(TAG, true).await;
    w.advance(Duration::from_secs(3));
    let second = w.pics_msg(TAG, "dropped with the session", &[Pic::png("pasted")]);
    let second_id = w.fire_pics(&second).await;
    w.phone.until(&second_id, ActState::Queued).await;
    assert_eq!(staged(&w.images_dir()).len(), 1);
    w.sat.session_mgr.lock().unwrap().stop(TAG);
    assert_eq!(
        w.phone.story(&second_id).await,
        vec![(ActState::Refused, Some(ActRefusal::SessionEnded))]
    );
    assert_eq!(staged(&w.images_dir()), Vec::<PathBuf>::new());
    let _ = std::fs::write(&hold, "");
}

#[tokio::test]
async fn a_take_back_hands_the_mac_the_path_and_keeps_the_file() {
    let (mut w, fake) = world().await;
    let mut local = w.attach(TAG).await;
    w.app.watch_queue(TAG).await;
    let hold = hold_turn(&w, &mut local, &fake).await;

    let pic = Pic::png("app_screen");
    let send = w.pics_msg(TAG, "take me back", std::slice::from_ref(&pic));
    let id = w.fire_pics(&send).await;
    w.phone.until(&id, ActState::Queued).await;
    let queue = w
        .app
        .queue_until("the device entry", |e| {
            e.iter().any(|x| x.kind == QueueEntryKindWire::Device)
        })
        .await;
    let entry = queue
        .iter()
        .find(|x| x.kind == QueueEntryKindWire::Device)
        .unwrap();
    let (code, text, images) = w.app.take_back_all(TAG, &entry.id).await;
    assert_eq!(code, QueueResultCode::TakenBack);
    assert_eq!(text.as_deref(), Some("take me back"));
    let path = w.images_dir().join(format!("{id}-0.png"));
    assert_eq!(images, [path.to_string_lossy().into_owned()]);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        pic.bytes,
        "the Mac's composer can still read it"
    );
    assert_eq!(w.phone.story(&id).await, vec![(ActState::TakenBack, None)]);

    std::fs::write(&hold, "").unwrap();
    local.send(&typed(TAG, "barrier")).await;
    Rig::wait_until("the barrier", || {
        user_texts(&fake).iter().any(|t| t == "barrier")
    })
    .await;
    assert!(!user_texts(&fake).iter().any(|t| t == "take me back"));
    assert!(path.exists());
}

#[tokio::test]
async fn pictures_older_than_a_day_are_swept_when_one_is_staged_and_at_start() {
    let (mut w, fake) = world().await;
    // A first send makes the directory.
    let first = w.pics_msg(TAG, "first", &[Pic::png("photo")]);
    assert_eq!(
        w.run_pics(&first).await.last(),
        Some(&(ActState::Delivered, None))
    );
    let kept_after_delivery = w.images_dir().join(format!("{}-0.png", first.action_id));
    assert!(kept_after_delivery.exists(), "kept after delivery");

    let old = w.images_dir().join("old-0.png");
    let young = w.images_dir().join("young-0.png");
    std::fs::write(&old, b"o").unwrap();
    std::fs::write(&young, b"y").unwrap();
    let age = |p: &Path, secs: u64| {
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    };
    age(&old, 24 * 3600 + 120);
    age(&young, 23 * 3600);

    w.advance(Duration::from_secs(3));
    let second = w.pics_msg(TAG, "second", &[Pic::png("photo")]);
    assert_eq!(
        w.run_pics(&second).await.last(),
        Some(&(ActState::Delivered, None))
    );
    assert!(!old.exists(), "older than a day: swept");
    assert!(young.exists(), "younger than a day: kept");
    assert!(kept_after_delivery.exists());
    Rig::wait_until("both reached the CLI", || user_frames(&fake).len() == 2).await;

    // A satellite starting up sweeps too (here with the directory named by
    // the environment, as a test or an operator may).
    let dir = w.sat.tmp.path().join("named-images");
    std::fs::create_dir_all(&dir).unwrap();
    let stale = dir.join("stale-0.jpg");
    let fresh = dir.join("fresh-0.jpg");
    std::fs::write(&stale, b"s").unwrap();
    std::fs::write(&fresh, b"f").unwrap();
    age(&stale, 25 * 3600);
    std::env::set_var(nostromo::ipc::act::image_staging::DIR_ENV, &dir);
    let other = fake_primary().await;
    let started = start(other.url(), "tok", "other", Egress::Personal, true);
    Rig::wait_until("the new satellite's executor", || {
        started.server.act_executor().is_some()
    })
    .await;
    std::env::remove_var(nostromo::ipc::act::image_staging::DIR_ENV);
    assert!(!stale.exists(), "swept at start");
    assert!(fresh.exists());
}

#[tokio::test]
async fn a_sign_in_resend_writes_the_same_picture_again() {
    let mut w = World::new(true).await;
    let auth = w.sat.tmp.path().join("auth");
    std::fs::write(&auth, "expired").unwrap();
    let fake = spawn_fake_session_with_auth(&w.sat, TAG, &auth);
    open_registry(&w.sat, &[(TAG, "/code/blog")]);

    let pic = Pic::jpeg("photo");
    let send = w.pics_msg(TAG, "after you sign in", std::slice::from_ref(&pic));
    w.fire_pics(&send).await;
    Rig::wait_until("the CLI to read it once", || user_frames(&fake).len() == 1).await;
    let hold_id = {
        let mut found = None;
        let deadline = Instant::now() + READ_TIMEOUT;
        while found.is_none() {
            assert!(Instant::now() < deadline, "no sign-in hold");
            if let ServerMsg::ClaudeLoginState { sessions, .. } =
                w.sat.session_mgr.lock().unwrap().login_snapshot()
            {
                found = sessions
                    .into_iter()
                    .find(|s: &ClaudeLoginSession| s.tag == TAG)
                    .and_then(|s| s.hold_id);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        found.unwrap()
    };
    // The picture waits on disk for the resend.
    assert_eq!(staged(&w.images_dir()).len(), 1);

    std::fs::write(&auth, "ok").unwrap();
    assert_eq!(
        w.sat
            .session_mgr
            .lock()
            .unwrap()
            .resend_held(TAG, &hold_id, ResendTrigger::Manual),
        ResendOutcome::Resent
    );
    Rig::wait_until("the CLI to read it again", || user_frames(&fake).len() == 2).await;
    let frames = user_frames(&fake);
    for f in &frames {
        assert_eq!(
            frame_images(f),
            vec![("image/jpeg".to_string(), pic.bytes.clone())],
            "{}",
            frame_text(f)
        );
    }
    assert_eq!(frame_text(&frames[0]), frame_text(&frames[1]));
}

// ═════════════════════════════════════════════════════════════════════════════
// what the Mac's Device activity shows
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_received_and_delivered_lines_carry_the_count_and_bytes_never_the_picture() {
    let (mut w, _fake) = world().await;
    let pics = [
        Pic::new("image/png", "photo", padded(png(2, 3), 1_000)),
        Pic::new("image/jpeg", "pasted", padded(jpeg(9, 9), 2_345)),
    ];
    let send = w.pics_msg(TAG, "two for the log", &pics);
    assert_eq!(
        w.run_pics(&send).await.last(),
        Some(&(ActState::Delivered, None))
    );
    let log = sat_log(&w.sat);
    Rig::wait_until("the delivered line", || {
        the_activity_lines(&log, &send.action_id)
            .iter()
            .any(|e| e.result == Some(ActState::Delivered))
    })
    .await;
    let lines: Vec<(ActivityKind, Option<ActState>, u32, u64)> =
        the_activity_lines(&log, &send.action_id)
            .iter()
            .map(|e| (e.kind, e.result, e.image_count, e.image_bytes))
            .collect();
    assert_eq!(
        lines,
        [
            (
                ActivityKind::SentMessage,
                Some(ActState::Received),
                2,
                3_345
            ),
            (
                ActivityKind::SentMessage,
                Some(ActState::Delivered),
                2,
                3_345
            ),
        ]
    );
    // A text-only send's lines carry neither key.
    w.advance(Duration::from_secs(3));
    let words = w.send_msg(TAG, "no pictures");
    let words_id = action_id(&words);
    assert_eq!(
        w.run(&words).await.last(),
        Some(&(ActState::Delivered, None))
    );

    let allowed = [
        "ts",
        "device_id",
        "device_name",
        "host",
        "tag",
        "focus_label",
        "kind",
        "action_id",
        "result",
        "reason",
        "suppressed",
        "image_count",
        "image_bytes",
    ];
    for path in [&log, &primary_log(&w.primary)] {
        let raw = raw_log(path);
        for line in raw.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            for key in v.as_object().unwrap().keys() {
                assert!(allowed.contains(&key.as_str()), "{key} in {line}");
            }
            if v["action_id"] == words_id.as_str() {
                assert!(v.get("image_count").is_none() && v.get("image_bytes").is_none());
            }
        }
        for p in &pics {
            let b64 = p.b64();
            let window = &b64[b64.len() / 2 - 20..b64.len() / 2 + 20];
            assert!(!raw.contains(window), "picture data in {}", path.display());
            let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(&p.bytes));
            assert!(!raw.contains(&digest), "a digest in {}", path.display());
            let hex: String = Sha256::digest(&p.bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert!(!raw.contains(&hex), "a hex digest in {}", path.display());
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// the gate frame, the Welcome feature, and the wire for older peers
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_primary_lists_the_picture_feature_and_every_gate_frame_carries_the_limits() {
    let (mut w, _fake) = world().await;
    let features = w.phone.conn.features();
    assert!(features.iter().any(|f| f == "act"), "{features:?}");
    assert!(
        features.iter().any(|f| f == "device_act_images_v1"),
        "{features:?}"
    );
    // A routed attach is told what pictures the satellite takes, open or closed.
    w.phone
        .conn
        .send(&ClientMsg::FocusList {
            host: Some("sat".into()),
        })
        .await;
    w.phone
        .conn
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    w.phone
        .conn
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some("sat".into()),
            approval_cards: false,
        })
        .await;
    let want = ImageLimitsWire {
        max_images: 3,
        max_image_bytes: 1_048_576,
        max_total_bytes: 1_572_864,
        max_edge_px: 2048,
    };
    let gate = w
        .phone
        .conn
        .next_matching("the gate frame", |m| {
            matches!(m, ServerMsg::SessionDeviceGate { .. })
        })
        .await;
    match gate {
        ServerMsg::SessionDeviceGate { open, images, .. } => {
            assert!(open);
            assert_eq!(images, Some(want));
        }
        _ => unreachable!(),
    }
    w.app.set_gate(TAG, false).await;
    let closed = w
        .phone
        .conn
        .next_matching("the gate closing", |m| {
            matches!(m, ServerMsg::SessionDeviceGate { open: false, .. })
        })
        .await;
    match closed {
        ServerMsg::SessionDeviceGate { images, .. } => assert_eq!(images, Some(want)),
        _ => unreachable!(),
    }
}

#[test]
fn a_text_only_send_is_byte_identical_to_one_from_a_phone_without_pictures() {
    let key = DeviceKey::new();
    let msg = Signer::new(&key, "dev_x").send("sat", TAG, "hi", 1_795_000_000_000);
    let json = serde_json::to_value(&msg).unwrap();
    assert!(json.get("images").is_none(), "{json}");
    let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
    assert_eq!(keys.len(), 5, "{keys:?}");
}

/// A satellite from before pictures does not know `images`: it reads the frame
/// as a text-only send, verifies the signature as `send` over the text, and
/// refuses it `bad_proof`. Never a panic, never delivered without its pictures.
#[test]
fn an_older_satellite_reads_a_picture_send_as_text_only_and_it_fails_bad_proof() {
    use nostromo::ipc::act::images;
    use nostromo::ipc::act::proof::PublicKey;
    use nostromo::ipc::act::rules::Action;

    let key = DeviceKey::new();
    let public = PublicKey::from_bytes(&key.public_bytes()).unwrap();
    let pics = [Pic::png("photo"), Pic::jpeg("app_screen")];
    let send = Signer::new(&key, "dev_x").pics("sat", TAG, "look", &pics, 1_795_000_000_000);

    // The new reader verifies it.
    let new: ClientMsg = serde_json::from_value(send.json.clone()).unwrap();
    let action = Action::of(&new).unwrap();
    let checked = images::check(action.images).unwrap();
    assert!(action
        .with_checked(&checked)
        .verify(&public, "dev_x", "sat"));

    // The older reader's struct has no `images`: the key is dropped.
    let mut old_view = send.json.clone();
    old_view.as_object_mut().unwrap().remove("images");
    let old: ClientMsg = serde_json::from_value(old_view).unwrap();
    let action = Action::of(&old).unwrap();
    assert_eq!(action.signed_kind(), "send");
    let checked = images::check(action.images).unwrap();
    assert!(checked.is_empty());
    assert!(
        !action
            .with_checked(&checked)
            .verify(&public, "dev_x", "sat"),
        "a picture signature verified as a text-only send"
    );
}

#[test]
fn nothing_of_a_picture_send_may_leave_a_work_host() {
    use nostromo::ipc::act::{ActivityEntry, ActivityKind};
    use nostromo::ipc::peer::{redact_for_uplink_metadata, SensitiveTags};
    use nostromo::ipc::stream_json::Turn;

    let tags = SensitiveTags::default();
    let turn: Turn = serde_json::from_value(json!({
        "id": "t1", "user_input": "(image attached)", "blocks": [], "is_complete": false,
        "image_count": 2,
    }))
    .unwrap();
    assert_eq!(turn.image_count, 2);
    let entry: ActivityEntry = serde_json::from_value(json!({
        "ts": "2026-12-08T10:00:00Z", "device_id": "dev_x", "device_name": "Phone",
        "host": "sat", "tag": TAG, "kind": "sent_message", "action_id": fresh_action_id(),
        "result": "received", "image_count": 2, "image_bytes": 1234,
    }))
    .unwrap();
    let frames = vec![
        ServerMsg::SessionDeviceGate {
            tag: TAG.into(),
            host: None,
            open: true,
            approvals: None,
            images: Some(ImageLimitsWire::current()),
        },
        ServerMsg::DeviceActResult {
            action_id: fresh_action_id(),
            host: "sat".into(),
            state: ActState::Refused,
            reason: Some(ActRefusal::ImageTooLarge),
            at_ms: 1,
            server_time_ms: 2,
            by: None,
            choice: None,
            revision: None,
            run_id: None,
            tag: None,
        },
        ServerMsg::DeviceActivity {
            request_id: "r1".into(),
            entries: vec![entry],
        },
        ServerMsg::SessionTurns {
            tag: TAG.into(),
            turns: vec![turn.clone()],
            host: None,
        },
        ServerMsg::SessionTurnDelta {
            tag: TAG.into(),
            delta: TurnDelta::TurnStarted { turn },
            host: None,
        },
    ];
    for frame in frames {
        let shown = format!("{frame:?}");
        assert!(
            redact_for_uplink_metadata(frame, &[7u8; 32], &tags).is_none(),
            "{shown}"
        );
    }
}
