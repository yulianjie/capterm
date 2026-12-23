use super::*;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[test]
fn window_resolution_fits_physical_pixels_within_frame_limits() {
    assert_eq!(window_resolution(901.6, 643.4), Some((902, 643)));
    assert_eq!(window_resolution(0., 720.), None);
    assert_eq!(window_resolution(1920., f32::NAN), None);
    assert_eq!(window_resolution(16384., 2048.), Some((8192, 1024)));
    assert_eq!(window_resolution(8192., 8192.), Some((4096, 4096)));
    for (w, h) in [(7680., 4320.), (5120., 2880.), (4320., 7680.)] {
        let (width, height) = window_resolution(w, h).unwrap();
        assert!(frame_pixels(width, height).is_ok());
        assert!((f32::from(width) / f32::from(height) - w / h).abs() < 0.001);
    }
}

async fn exchange(server: impl AsyncFnOnce(TcpStream), client: impl AsyncFnOnce(u16)) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    timeout(Duration::from_secs(5), async {
        tokio::join!(
            async {
                let (stream, _) = listener.accept().await.unwrap();
                server(stream).await;
            },
            client(port),
        );
    })
    .await
    .expect("mock VNC server and client should finish");
}

async fn expect_message(stream: &mut TcpStream, expected: &[u8]) {
    let mut actual = vec![0; expected.len()];
    stream.read_exact(&mut actual).await.unwrap();
    assert_eq!(actual, expected);
}

async fn server_init(stream: &mut TcpStream, width: u16, height: u16) {
    expect_message(stream, &[1]).await;
    let mut message = Vec::new();
    message.extend_from_slice(&width.to_be_bytes());
    message.extend_from_slice(&height.to_be_bytes());
    message.extend_from_slice(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
    message.extend_from_slice(&4u32.to_be_bytes());
    message.extend_from_slice(b"Mock");
    stream.write_all(&message).await.unwrap();
}

async fn accept_none_38(stream: &mut TcpStream, width: u16, height: u16) {
    stream.write_all(b"RFB 003.008\n").await.unwrap();
    expect_message(stream, b"RFB 003.008\n").await;
    stream.write_all(&[2, 19, 1]).await.unwrap();
    expect_message(stream, &[1]).await;
    stream.write_all(&[0, 0, 0, 0]).await.unwrap();
    server_init(stream, width, height).await;
}

async fn expect_setup(stream: &mut TcpStream, width: u16, height: u16) {
    expect_message(
        stream,
        &[
            0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
        ],
    )
    .await;
    expect_message(
        stream,
        &[
            2, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0, 0, 255, 255, 255, 33, 255, 255, 254, 204, 192, 161,
            229, 206,
        ],
    )
    .await;
    let [w0, w1] = width.to_be_bytes();
    let [h0, h1] = height.to_be_bytes();
    expect_message(stream, &[3, 0, 0, 0, 0, 0, w0, w1, h0, h1]).await;
}

async fn next_frame(status: &mut watch::Receiver<Status>) -> Frame {
    loop {
        status.changed().await.unwrap();
        if let Status::Frame(frame) = &*status.borrow_and_update() {
            return frame.take().expect("frame is available to the viewer");
        }
    }
}

#[test]
fn viewer_takes_pixels_without_leaving_a_copy_in_the_watch_channel() {
    let frame = Frame::new(2, 3).unwrap();
    let pixels = frame.bgra.as_ptr();
    let snapshot = FrameSnapshot::new(frame);
    let (_sender, receiver) = watch::channel(Status::Frame(snapshot.clone()));
    let Status::Frame(published) = &*receiver.borrow() else {
        panic!("expected a frame");
    };
    let taken = published.take().unwrap();
    assert_eq!(taken.bgra.as_ptr(), pixels);
    assert!(snapshot.take().is_none());
}

#[tokio::test]
async fn receives_pixels_and_sends_input_during_a_partial_update() {
    let (observed, mut observations) = mpsc::channel(1);
    exchange(
        async move |mut stream| {
            accept_none_38(&mut stream, 2, 3).await;
            expect_setup(&mut stream, 2, 3).await;

            // Interleave harmless server messages and a fragmented raw rectangle.
            stream
                .write_all(&[2, 3, 0, 0, 0, 0, 0, 0, 2, b'o', b'k'])
                .await
                .unwrap();
            stream
                .write_all(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 3, 0, 0, 0, 0])
                .await
                .unwrap();
            stream.write_all(&[1, 2, 3, 9, 4, 5, 6, 0]).await.unwrap();
            expect_message(&mut stream, &[6, 0, 0, 0, 0, 0, 0, 2, b'h', b'i']).await;
            expect_message(&mut stream, &[4, 1, 0, 0, 0, 0, 255, 13]).await;
            expect_message(&mut stream, &[4, 0, 0, 0, 0, 0, 255, 13]).await;
            expect_message(&mut stream, &[5, 1, 0, 1, 0, 2]).await;
            stream
                .write_all(&[7, 8, 9, 0, 10, 11, 12, 0, 13, 14, 15, 0, 16, 17, 18, 0])
                .await
                .unwrap();

            expect_message(&mut stream, &[3, 1, 0, 0, 0, 0, 0, 2, 0, 3]).await;
            assert_eq!(observations.recv().await, Some(1));

            // Copy the first two rows down one row, in an overlapping rectangle.
            stream
                .write_all(&[0, 0, 0, 1, 0, 0, 0, 1, 0, 2, 0, 2, 0, 0, 0, 1, 0, 0, 0, 0])
                .await
                .unwrap();
            expect_message(&mut stream, &[3, 1, 0, 0, 0, 0, 0, 2, 0, 3]).await;
            assert_eq!(observations.recv().await, Some(2));

            stream
                .write_all(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 2, 255, 255, 255, 33])
                .await
                .unwrap();
            expect_message(&mut stream, &[3, 0, 0, 0, 0, 0, 0, 1, 0, 2]).await;
            assert_eq!(observations.recv().await, Some(3));
        },
        async move |port| {
            let (input, receiver) = mpsc::channel(4);
            let (status, mut frames) = watch::channel(Status::Connecting);
            let (events, mut rx) = mpsc::channel(4);
            let (result, ()) = tokio::join!(
                run("127.0.0.1", port, None, receiver, status, events),
                async {
                    frames.changed().await.unwrap();
                    assert!(matches!(&*frames.borrow_and_update(), Status::Connected));
                    input.send(Input::Clipboard("hi".into())).await.unwrap();
                    input
                        .send(Input::Key {
                            keysym: 0xff0d,
                            down: true,
                        })
                        .await
                        .unwrap();
                    input
                        .send(Input::Key {
                            keysym: 0xff0d,
                            down: false,
                        })
                        .await
                        .unwrap();
                    input
                        .send(Input::Pointer {
                            buttons: 1,
                            x: 1,
                            y: 2,
                        })
                        .await
                        .unwrap();

                    let full = next_frame(&mut frames).await;
                    assert_eq!(
                        rx.recv().await,
                        Some(Event::Desktop {
                            width: 2,
                            height: 3,
                            layout: Layout::Fixed
                        })
                    );
                    assert_eq!(rx.recv().await, Some(Event::Clipboard("ok".into())));
                    assert_eq!((full.width, full.height), (2, 3));
                    assert_eq!(
                        full.bgra,
                        [
                            1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15,
                            255, 16, 17, 18, 255
                        ]
                    );
                    observed.send(1).await.unwrap();

                    let copied = next_frame(&mut frames).await;
                    assert_eq!(copied.bgra[8..], full.bgra[..16]);
                    observed.send(2).await.unwrap();

                    let resized = next_frame(&mut frames).await;
                    assert_eq!((resized.width, resized.height), (1, 2));
                    assert_eq!(resized.bgra, [0, 0, 0, 255, 0, 0, 0, 255]);
                    observed.send(3).await.unwrap();
                }
            );
            result.unwrap();
        },
    )
    .await;
}

#[tokio::test]
async fn probes_legacy_none_handshakes() {
    for (banner, reply, offer) in [
        (b"RFB 003.005\n", b"RFB 003.003\n", &[0, 0, 0, 1][..]),
        (b"RFB 003.007\n", b"RFB 003.007\n", &[1, 1][..]),
    ] {
        exchange(
            async move |mut stream| {
                stream.write_all(banner).await.unwrap();
                expect_message(&mut stream, reply).await;
                stream.write_all(offer).await.unwrap();
                if offer.len() == 2 {
                    expect_message(&mut stream, &[1]).await;
                }
                server_init(&mut stream, 640, 480).await;
            },
            async |port| probe("127.0.0.1", port, None).await.unwrap(),
        )
        .await;
    }
}

#[tokio::test]
async fn negotiates_classic_vnc_password_when_both_modes_are_available() {
    exchange(
        async |mut stream| {
            stream.write_all(b"RFB 003.008\n").await.unwrap();
            expect_message(&mut stream, b"RFB 003.008\n").await;
            stream.write_all(&[2, 1, 2]).await.unwrap();
            expect_message(&mut stream, &[2]).await;
            stream
                .write_all(&(0..16).collect::<Vec<_>>())
                .await
                .unwrap();
            // The independent DES-ECB result for the VNC bit-reversed key 0e86ceceeef64e26.
            expect_message(
                &mut stream,
                &hex::decode("b866924125c8eebb9debc1db61c538e2").unwrap(),
            )
            .await;
            stream.write_all(&[0, 0, 0, 0]).await.unwrap();
            server_init(&mut stream, 640, 480).await;
        },
        async |port| {
            probe("127.0.0.1", port, Some("passwordsuffix"))
                .await
                .unwrap()
        },
    )
    .await;
}

#[tokio::test]
async fn reports_incompatible_security_negotiation() {
    for (offered, password, expected) in [
        (2, None, "VNC 服务器要求密码"),
        (19, None, "不受支持的 VNC 安全类型"),
        (1, Some("required"), "VNC 服务器未提供密码认证"),
    ] {
        exchange(
            async move |mut stream| {
                stream.write_all(b"RFB 003.008\n").await.unwrap();
                expect_message(&mut stream, b"RFB 003.008\n").await;
                stream.write_all(&[1, offered]).await.unwrap();
                assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
            },
            async move |port| {
                let error = probe("127.0.0.1", port, password).await.unwrap_err();
                assert!(format!("{error:#}").contains(expected));
            },
        )
        .await;
    }
}

#[tokio::test]
async fn reports_the_server_reason_on_authentication_failure() {
    exchange(
        async |mut stream| {
            stream.write_all(b"RFB 003.008\n").await.unwrap();
            expect_message(&mut stream, b"RFB 003.008\n").await;
            stream.write_all(&[1, 2]).await.unwrap();
            expect_message(&mut stream, &[2]).await;
            stream.write_all(&[0; 16]).await.unwrap();
            stream.read_exact(&mut [0; 16]).await.unwrap();
            stream.write_u32(1).await.unwrap();
            stream.write_u32(6).await.unwrap();
            stream.write_all(b"denied").await.unwrap();
        },
        async |port| {
            let error = probe("127.0.0.1", port, Some("invalid")).await.unwrap_err();
            assert!(format!("{error:#}").contains("VNC 认证失败：denied"));
        },
    )
    .await;
}

#[tokio::test]
async fn rejects_frames_and_rectangles_that_exceed_bounds() {
    exchange(
        async |mut stream| {
            stream.write_all(b"RFB 003.003\n").await.unwrap();
            expect_message(&mut stream, b"RFB 003.003\n").await;
            stream.write_u32(1).await.unwrap();
            expect_message(&mut stream, &[1]).await;
            stream.write_all(&[0xff; 4]).await.unwrap();
        },
        async |port| {
            let error = probe("127.0.0.1", port, None).await.unwrap_err();
            assert!(format!("{error:#}").contains("桌面尺寸超出支持范围"));
        },
    )
    .await;

    exchange(
        async |mut stream| {
            accept_none_38(&mut stream, 2, 2).await;
            expect_setup(&mut stream, 2, 2).await;
            stream
                .write_all(&[0, 0, 0, 1, 0, 1, 0, 0, 0, 2, 0, 2, 0, 0, 0, 0])
                .await
                .unwrap();
            assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
        },
        async |port| {
            let (_input, receiver) = mpsc::channel(1);
            let (status, _receiver) = watch::channel(Status::Connecting);
            let (events, _rx) = mpsc::channel(4);
            let error = run("127.0.0.1", port, None, receiver, status, events)
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains("帧矩形超出桌面边界"));
        },
    )
    .await;
}

#[tokio::test]
async fn closing_the_input_stops_a_stalled_frame_read() {
    let (sent, stalled) = oneshot::channel();
    exchange(
        async move |mut stream| {
            accept_none_38(&mut stream, 2, 2).await;
            expect_setup(&mut stream, 2, 2).await;
            stream.write_u8(0).await.unwrap();
            sent.send(()).unwrap();
            // Closing with pending input can reset the peer's socket.
            match stream.read(&mut [0]).await {
                Ok(0) => (),
                Err(error) if error.kind() == ErrorKind::ConnectionReset => (),
                result => panic!("expected the VNC client to close, got {result:?}"),
            }
        },
        async move |port| {
            let (input, receiver) = mpsc::channel(1);
            let (status, _status_receiver) = watch::channel(Status::Connecting);
            let (events, _rx) = mpsc::channel(4);
            let (result, ()) = tokio::join!(
                run("127.0.0.1", port, None, receiver, status, events),
                async {
                    stalled.await.unwrap();
                    drop(input);
                }
            );
            result.unwrap();
        },
    )
    .await;
}

#[tokio::test]
async fn dropping_the_status_receiver_stops_a_stalled_handshake() {
    let (accepted, connected) = oneshot::channel();
    exchange(
        async move |mut stream| {
            accepted.send(()).unwrap();
            assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
        },
        async move |port| {
            let (_input, receiver) = mpsc::channel(1);
            let (status, status_receiver) = watch::channel(Status::Connecting);
            let (events, _rx) = mpsc::channel(4);
            let (result, ()) = tokio::join!(
                run("127.0.0.1", port, None, receiver, status, events),
                async {
                    connected.await.unwrap();
                    drop(status_receiver);
                }
            );
            result.unwrap();
        },
    )
    .await;
}

fn layout_rect(width: u16, height: u16, reason: u16, result: u16) -> Vec<u8> {
    let mut bytes = vec![0, 0, 0, 1];
    for value in [reason, result, width, height] {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    bytes.extend_from_slice(&(-308i32).to_be_bytes());
    bytes.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 42, 0, 0, 0, 0]);
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[0x80, 0, 0, 5]);
    bytes
}

#[tokio::test]
async fn negotiates_resolution_and_keeps_the_desktop_on_rejection() {
    let (done, wait) = oneshot::channel();
    exchange(
        async move |mut stream| {
            accept_none_38(&mut stream, 640, 480).await;
            expect_setup(&mut stream, 640, 480).await;
            stream
                .write_all(&layout_rect(640, 480, 0, 0))
                .await
                .unwrap();
            expect_message(&mut stream, &[3, 1, 0, 0, 0, 0, 2, 128, 1, 224]).await;
            for (w, h, result) in [(2560u16, 1440u16, 0), (3840, 2160, 1), (3840, 2160, 0)] {
                let [a, b] = w.to_be_bytes();
                let [c, d] = h.to_be_bytes();
                expect_message(
                    &mut stream,
                    &[
                        251, 0, a, b, c, d, 1, 0, 0, 0, 0, 42, 0, 0, 0, 0, a, b, c, d, 0x80, 0, 0,
                        5,
                    ],
                )
                .await;
                let (reply, current) = if result == 0 {
                    (layout_rect(w, h, 1, result), (w, h))
                } else {
                    (layout_rect(0, 0, 1, result), (2560, 1440))
                };
                stream.write_all(&reply).await.unwrap();
                expect_message(&mut stream, &update_request(current.0, current.1, true)).await;
            }
            // A raw rectangle at the last pixel of the 4K frame.
            stream
                .write_all(&[
                    0, 0, 0, 1, 14, 255, 8, 111, 0, 1, 0, 1, 0, 0, 0, 0, 1, 2, 3, 0,
                ])
                .await
                .unwrap();
            expect_message(&mut stream, &update_request(3840, 2160, true)).await;
            wait.await.unwrap();
        },
        async move |port| {
            let (input, receiver) = mpsc::channel(4);
            let (status, mut frames) = watch::channel(Status::Connecting);
            let (events, mut rx) = mpsc::channel(4);
            let (result, ()) = tokio::join!(
                run("127.0.0.1", port, None, receiver, status, events),
                async {
                    assert!(matches!(
                        rx.recv().await,
                        Some(Event::Desktop {
                            layout: Layout::Fixed,
                            ..
                        })
                    ));
                    let Some(Event::Desktop {
                        layout: Layout::Single(screen),
                        ..
                    }) = rx.recv().await
                    else {
                        panic!()
                    };
                    for (width, height, accepted) in
                        [(2560, 1440, true), (3840, 2160, false), (3840, 2160, true)]
                    {
                        input
                            .send(Input::Resize {
                                width,
                                height,
                                screen,
                            })
                            .await
                            .unwrap();
                        if accepted {
                            assert_eq!(
                                rx.recv().await,
                                Some(Event::Desktop {
                                    width,
                                    height,
                                    layout: Layout::Single(screen)
                                })
                            );
                        } else {
                            assert!(matches!(rx.recv().await, Some(Event::Notice(_))));
                        }
                    }
                    loop {
                        let frame = next_frame(&mut frames).await;
                        if frame.bgra.ends_with(&[1, 2, 3, 255]) {
                            assert_eq!((frame.width, frame.height), (3840, 2160));
                            break;
                        }
                    }
                    done.send(()).unwrap();
                }
            );
            result.unwrap();
        },
    )
    .await;
}
