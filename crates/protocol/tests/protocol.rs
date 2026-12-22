#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;
use rplot_protocol::*;
use std::io::{Cursor, Read, Write};

fn sample_to_viewer() -> Vec<ToViewer> {
    let size = Size {
        width: 720.0,
        height: 576.0,
    };
    vec![
        ToViewer::Hello {
            session_id: 42,
            pid: 1234,
            label: "R 4.6.2 (pid 1234)".into(),
        },
        ToViewer::History {
            rev: 7,
            plots: vec![1, 2, 5],
        },
        ToViewer::PlotChanged {
            plot_id: 5,
            rev: 7,
            size,
            zoom: 1.0,
            svg: "<svg/>".into(),
        },
        ToViewer::PlotRemoved { plot_id: 2 },
        ToViewer::RenderResult {
            request_id: 9,
            plot_id: 5,
            rev: 8,
            size,
            zoom: 2.0,
            svg: "<svg>é</svg>".into(),
        },
        ToViewer::Exported {
            request_id: 10,
            result: Ok(vec![0x25, 0x50, 0x44, 0x46]),
        },
        ToViewer::Exported {
            request_id: 11,
            result: Err("R is busy".into()),
        },
        ToViewer::Busy { request_id: 9 },
        ToViewer::DeviceActive(false),
        ToViewer::SessionClosed,
    ]
}

fn sample_to_session() -> Vec<ToSession> {
    let size = Size {
        width: 800.5,
        height: 600.25,
    };
    vec![
        ToSession::HelloAck { window_size: size },
        ToSession::RenderRequest {
            request_id: 1,
            plot_id: 3,
            size,
            zoom: 1.5,
        },
        ToSession::RemovePlot { plot_id: 3 },
        ToSession::Export {
            request_id: 2,
            plot_id: 3,
            size,
            zoom: 1.0,
            format: ExportFormat::Pdf,
        },
    ]
}

#[test]
fn round_trip_every_message() {
    let mut buf = Vec::new();
    for m in sample_to_viewer() {
        write_frame(&mut buf, &m).unwrap();
    }
    let mut r = Cursor::new(buf);
    for m in sample_to_viewer() {
        let got: ToViewer = read_frame(&mut r).unwrap().unwrap();
        assert_eq!(got, m);
    }
    assert!(
        read_frame::<_, ToViewer>(&mut r).unwrap().is_none(),
        "clean EOF"
    );

    let mut buf = Vec::new();
    for m in sample_to_session() {
        write_frame(&mut buf, &m).unwrap();
    }
    let mut r = Cursor::new(buf);
    for m in sample_to_session() {
        let got: ToSession = read_frame(&mut r).unwrap().unwrap();
        assert_eq!(got, m);
    }
}

#[test]
fn large_svg_round_trips() {
    let svg = "x".repeat(10 * 1024 * 1024);
    let m = ToViewer::PlotChanged {
        plot_id: 1,
        rev: 1,
        size: Size {
            width: 1.0,
            height: 1.0,
        },
        zoom: 1.0,
        svg,
    };
    let bytes = encode(&m).unwrap();
    let got: ToViewer = read_frame(&mut Cursor::new(bytes)).unwrap().unwrap();
    assert_eq!(got, m);
}

#[test]
fn truncated_frames_are_errors() {
    let bytes = encode(&sample_to_viewer()[2]).unwrap();
    // Every proper prefix except the empty one is a truncation.
    for cut in 1..bytes.len() {
        let r = read_frame::<_, ToViewer>(&mut Cursor::new(&bytes[..cut]));
        assert!(
            matches!(r, Err(FrameError::Truncated)),
            "cut at {cut}: {r:?}"
        );
    }
}

#[test]
fn oversized_length_is_rejected_without_allocating() {
    let len = (MAX_FRAME as u32 + 1).to_le_bytes();
    let r = read_frame::<_, ToViewer>(&mut Cursor::new(len.to_vec()));
    assert!(matches!(r, Err(FrameError::TooLarge(_))));
    let r = read_frame::<_, ToViewer>(&mut Cursor::new(u32::MAX.to_le_bytes().to_vec()));
    assert!(matches!(r, Err(FrameError::TooLarge(_))));
}

#[test]
fn oversized_message_is_not_encoded() {
    let svg = "x".repeat(MAX_FRAME + 1);
    let m = ToViewer::PlotChanged {
        plot_id: 1,
        rev: 1,
        size: Size {
            width: 1.0,
            height: 1.0,
        },
        zoom: 1.0,
        svg,
    };
    assert!(matches!(encode(&m), Err(FrameError::TooLarge(_))));
}

#[test]
fn garbage_payload_is_malformed() {
    let mut bytes = 3u32.to_le_bytes().to_vec();
    bytes.extend_from_slice(&[0xff, 0xff, 0xff]);
    let r = read_frame::<_, ToViewer>(&mut Cursor::new(bytes));
    assert!(matches!(r, Err(FrameError::Malformed(_))));
}

/// An in-memory duplex stream: reads from `input`, records writes.
struct Duplex {
    input: Cursor<Vec<u8>>,
    output: Vec<u8>,
}

impl Read for Duplex {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.input.read(buf)
    }
}

impl Write for Duplex {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.output.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn handshake_over_a_real_socket_pair() {
    let (mut a, mut b) = std::os::unix::net::UnixStream::pair().unwrap();
    let t = std::thread::spawn(move || accept_handshake(&mut b).map(|_| b));
    client_handshake(&mut a).unwrap();
    let mut b = t.join().unwrap().unwrap();
    // Frames flow after the handshake.
    write_frame(&mut a, &ToViewer::SessionClosed).unwrap();
    let got: ToViewer = read_frame(&mut b).unwrap().unwrap();
    assert_eq!(got, ToViewer::SessionClosed);
}

#[test]
fn viewer_reports_a_newer_client_readably() {
    let mut s = Duplex {
        input: Cursor::new(
            Preamble {
                version: PROTOCOL_VERSION + 1,
            }
            .to_bytes()
            .to_vec(),
        ),
        output: Vec::new(),
    };
    let err = accept_handshake(&mut s).unwrap_err();
    assert!(matches!(err, HandshakeError::VersionMismatch { .. }));
    let text = err.to_string();
    assert!(text.contains("Update rplot-viewer"), "{text}");
    // The viewer still answered, so the client can explain it too.
    assert_eq!(s.output.len(), 7);
    assert_eq!(s.output[6], 1);
}

#[test]
fn client_reports_an_older_viewer_readably() {
    let mut reply = Preamble {
        version: PROTOCOL_VERSION - 1,
    }
    .to_bytes()
    .to_vec();
    reply.push(1);
    let mut s = Duplex {
        input: Cursor::new(reply),
        output: Vec::new(),
    };
    let err = client_handshake(&mut s).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("Update rplot-viewer"), "{text}");
    assert!(
        text.contains(&format!("version {PROTOCOL_VERSION}")),
        "{text}"
    );
}

#[test]
fn wrong_magic_is_not_rplot() {
    let mut s = Duplex {
        input: Cursor::new(b"GET / HTTP/1.1\r\n".to_vec()),
        output: Vec::new(),
    };
    assert!(matches!(
        accept_handshake(&mut s),
        Err(HandshakeError::NotRplot)
    ));
}

#[test]
fn truncated_handshake_is_an_io_error() {
    let mut s = Duplex {
        input: Cursor::new(b"RPL".to_vec()),
        output: Vec::new(),
    };
    assert!(matches!(
        accept_handshake(&mut s),
        Err(HandshakeError::Io(_))
    ));
}

#[test]
fn private_dir_is_created_0700_and_checked() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(format!("rplot-proto-test-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = base.join("rplot");
    ensure_private_dir(&dir).unwrap();
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    // Opening it up to others is detected.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        ensure_private_dir(&dir),
        Err(PathError::Insecure(..))
    ));
    std::fs::remove_dir_all(&base).unwrap();
}

proptest! {
    #[test]
    fn random_bytes_never_panic(data in proptest::collection::vec(any::<u8>(), 0..512)) {
        let mut r = Cursor::new(data.clone());
        // Read until error or EOF; must never panic or hang.
        for _ in 0..64 {
            match read_frame::<_, ToViewer>(&mut r) {
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        let _ = decode::<ToSession>(&data);
        let mut d = Duplex { input: Cursor::new(data), output: Vec::new() };
        let _ = accept_handshake(&mut d);
    }

    #[test]
    fn random_messages_round_trip(plot_id in any::<u32>(), rev in any::<u32>(),
                                  w in 1.0f64..10000.0, h in 1.0f64..10000.0, svg in ".{0,200}") {
        let m = ToViewer::PlotChanged { plot_id, rev, size: Size { width: w, height: h }, zoom: 1.0, svg };
        let got: ToViewer = read_frame(&mut Cursor::new(encode(&m).unwrap())).unwrap().unwrap();
        prop_assert_eq!(got, m);
    }
}
