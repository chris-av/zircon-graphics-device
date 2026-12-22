//! A stand-in for an R session, for testing the viewer without R.
//!
//! Usage: fake_session <svg file>... [--hold SECONDS]
//! Sends each SVG as a new plot (one second apart), answers RenderRequests
//! with the last SVG (its size will not match: that is fine for a smoke
//! test), then holds the connection open and closes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rplot_protocol::*;
use std::os::unix::net::UnixStream;
use std::time::Duration;

fn svg_size(svg: &str) -> Size {
    let attr = |name: &str| -> f64 {
        let key = format!(" {name}=\"");
        svg.find(&key)
            .and_then(|i| svg[i + key.len()..].split('"').next())
            .and_then(|v| v.trim_end_matches("pt").trim_end_matches("px").parse().ok())
            .unwrap_or(720.0)
    };
    Size {
        width: attr("width"),
        height: attr("height"),
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut hold = 5u64;
    if let Some(i) = args.iter().position(|a| a == "--hold") {
        hold = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(5);
        args.drain(i..=(i + 1).min(args.len() - 1));
    }
    let path = socket_path().expect("socket path");
    let mut s = UnixStream::connect(&path).expect("connect to viewer");
    client_handshake(&mut s).expect("handshake");
    let pid = std::process::id();
    write_frame(
        &mut s,
        &ToViewer::Hello {
            session_id: pid as u64,
            pid,
            label: format!("fake session {pid}"),
        },
    )
    .unwrap();
    let ack: ToSession = read_frame(&mut s).unwrap().unwrap();
    println!("viewer says: {ack:?}");

    let mut reader = s.try_clone().unwrap();
    let svgs: Vec<String> = args
        .iter()
        .map(|p| std::fs::read_to_string(p).expect("read svg"))
        .collect();
    let last = svgs.last().cloned().unwrap_or_default();
    let mut w = s.try_clone().unwrap();
    std::thread::spawn(move || {
        while let Ok(Some(msg)) = read_frame::<_, ToSession>(&mut reader) {
            println!(
                "viewer asks: {}",
                match &msg {
                    ToSession::RenderRequest {
                        request_id,
                        plot_id,
                        size,
                        ..
                    } => format!(
                        "render #{request_id} plot {plot_id} at {}x{}",
                        size.width, size.height
                    ),
                    other => format!("{other:?}"),
                }
            );
            if let ToSession::RenderRequest {
                request_id,
                plot_id,
                zoom,
                ..
            } = msg
            {
                let svg = last.clone();
                let size = svg_size(&svg);
                let _ = write_frame(
                    &mut w,
                    &ToViewer::RenderResult {
                        request_id,
                        plot_id,
                        rev: 1000,
                        size,
                        zoom,
                        svg,
                    },
                );
            }
        }
    });

    let mut history = Vec::new();
    for (i, svg) in svgs.into_iter().enumerate() {
        let id = i as u32 + 1;
        history.push(id);
        write_frame(
            &mut s,
            &ToViewer::History {
                rev: id,
                plots: history.clone(),
            },
        )
        .unwrap();
        let size = svg_size(&svg);
        write_frame(
            &mut s,
            &ToViewer::PlotChanged {
                plot_id: id,
                rev: id,
                size,
                zoom: 1.0,
                svg,
            },
        )
        .unwrap();
        println!("sent plot {id}");
        std::thread::sleep(Duration::from_secs(1));
    }
    std::thread::sleep(Duration::from_secs(hold));
    write_frame(&mut s, &ToViewer::SessionClosed).unwrap();
}
