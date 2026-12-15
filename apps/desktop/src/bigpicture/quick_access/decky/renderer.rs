//! Duplex transport for the packaged, isolated GTK renderer. The only protocol
//! is JSON lines plus a length-delimited PNG immediately after a frame header.
//! There is no polling, WebKit address, plugin filename or token in argv.
use serde_json::Value;
use tokio::sync::mpsc::{Receiver, Sender};

pub(super) enum Event {
    Frame(egui::ColorImage),
    Message(Value),
}

// No OS error strings, paths, command payloads, JS, or renderer logs.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum Error {
    #[cfg(not(target_os = "linux"))]
    Unsupported,
    Unavailable,
    Command,
    Protocol,
    Frame,
    Timeout,
    Exited,
    Bridge(u8),
    Cancelled,
}

// Fixed for every installed client. The stand-alone synthetic controller
// supplies its own renderer module when running under CPU emulation.
pub(super) const fn mount_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(12)
}

pub(super) async fn run(boot: Value, input: Receiver<Value>, output: Sender<Event>) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    {
        let exe = std::env::current_exe().map_err(|_| Error::Unavailable)?;
        let helper = exe.parent().ok_or(Error::Unavailable)?.join("libexec/decky/start-host");
        linux::launch(helper, boot, input, output).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (boot, input, output);
        Err(Error::Unsupported)
    }
}

#[cfg(any(target_os = "linux", test))]
mod codec {
    use super::{Error, Value};
    use image::{ColorType, ImageDecoder, codecs::png::PngDecoder};
    use std::io::{self, Cursor};

    // bridge.py checks the whole receive buffer before splitting it. Leave
    // room for the rest of the final os.read, which can include the next line.
    const MAX_LINE: usize = 8 * 1024 * 1024 - 65536;
    pub(super) const MAX_PNG: usize = 6 * 1024 * 1024;
    // A Unicode scalar posted by the page can become two \uXXXX escapes
    // through json.dumps(ensure_ascii=True) on the bridge's wire.
    const MAX_POST: usize = 192 * 1024;
    pub(super) const MAX_HEADER: usize = MAX_POST * 12 + 1;

    pub(super) fn size(boot: &Value) -> Result<[usize; 2], Error> {
        let w = boot["width"].as_u64().filter(|n| (260..=1920).contains(n));
        let h = boot["height"].as_u64().filter(|n| (200..=1200).contains(n));
        if boot["action"] != "boot" || !boot["data"]["source"].is_string() || !boot["data"]["name"].is_string() {
            return Err(Error::Command);
        }
        Ok([w.ok_or(Error::Command)? as usize, h.ok_or(Error::Command)? as usize])
    }

    pub(super) fn line(value: &Value) -> Result<Vec<u8>, Error> {
        // Bound the escaped representation while serializing. Checking the
        // original string length doesn't constrain JSON expansion.
        struct Buffer(Vec<u8>);
        impl io::Write for Buffer {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if bytes.len() >= MAX_LINE - self.0.len() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut buf = Buffer(Vec::new());
        serde_json::to_writer(&mut buf, value).map_err(|_| Error::Command)?;
        buf.0.push(b'\n');
        Ok(buf.0)
    }

    pub(super) enum Header {
        Message(Value),
        Frame(usize),
    }

    pub(super) fn header(line: &[u8]) -> Result<Header, Error> {
        if line.len() > MAX_HEADER || line.last() != Some(&b'\n') {
            return Err(Error::Protocol);
        }
        // Do not grant the entire 12x escape allowance to arbitrary JSON
        // structure. Every UTF-16 escape needs at least half a posted scalar.
        // Bound that lower estimate before allocating a serde_json tree.
        if line.len() > MAX_POST + 1 {
            let mut rest = &line[..line.len() - 1];
            let mut units = 0;
            while !rest.is_empty() {
                let (width, cost) = match rest {
                    [b'\\', b'u', _, _, _, _, ..] => (6, 1),
                    [b'\\', _, ..] => (2, 2),
                    _ => (1, 2),
                };
                units += cost;
                if units > MAX_POST * 2 {
                    return Err(Error::Protocol);
                }
                rest = &rest[width..];
            }
        }
        let meta: Value = serde_json::from_slice(line).map_err(|_| Error::Protocol)?;
        match meta["type"].as_str() {
            Some("frame") if meta.as_object().is_some_and(|m| m.len() == 2) => {
                let count = meta["bytes"].as_u64().filter(|n| (1..=MAX_PNG as u64).contains(n));
                Ok(Header::Frame(count.ok_or(Error::Protocol)? as usize))
            }
            Some("call" | "cancel" | "service" | "back" | "close" | "keyboard" | "mounted" | "error" | "warning" | "bridge_open" | "bridge_send" | "bridge_close") => {
                Ok(Header::Message(meta))
            }
            _ => Err(Error::Protocol),
        }
    }

    fn check_png(png: &[u8], [w, h]: [usize; 2]) -> Result<(), Error> {
        // GTK sends one non-interlaced RGB(A)8 image. Reject a mismatching
        // IHDR before the codec allocates anything based on the file.
        if !(45..=MAX_PNG).contains(&png.len())
            || png[..16] != *b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
            || png[16..20] != (w as u32).to_be_bytes()
            || png[20..24] != (h as u32).to_be_bytes()
            || png[24] != 8
            || !matches!(png[25], 2 | 6)
            || png[26..29] != [0, 0, 0]
        {
            return Err(Error::Frame);
        }
        // The image decoder can finish at IDAT. Validate the rest of the
        // framing too, excluding APNG, truncation and concatenated images.
        let mut rest = &png[33..];
        let mut pixels = false;
        for _ in 0..4096 {
            if rest.len() < 12 {
                break;
            }
            let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            if n > rest.len() - 12 {
                break;
            }
            match &rest[4..8] {
                b"IDAT" => pixels = true,
                b"IHDR" | b"acTL" | b"fcTL" | b"fdAT" => break,
                b"IEND" => {
                    if pixels && rest == b"\0\0\0\0IEND\xaeB\x60\x82" {
                        return Ok(());
                    }
                    break;
                }
                _ => {}
            }
            rest = &rest[12 + n..];
        }
        Err(Error::Frame)
    }

    pub(super) fn decode(png: &[u8], size: [usize; 2]) -> Result<egui::ColorImage, Error> {
        check_png(png, size)?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(1920);
        limits.max_image_height = Some(1200);
        limits.max_alloc = Some(16 * 1024 * 1024);
        let decoder = PngDecoder::with_limits(Cursor::new(png), limits).map_err(|_| Error::Frame)?;
        let color = decoder.color_type();
        if decoder.dimensions() != (size[0] as u32, size[1] as u32) || !matches!(color, ColorType::Rgb8 | ColorType::Rgba8) {
            return Err(Error::Frame);
        }
        let mut data = vec![0; decoder.total_bytes() as usize];
        decoder.read_image(&mut data).map_err(|_| Error::Frame)?;
        Ok(if color == ColorType::Rgb8 {
            egui::ColorImage::from_rgb(size, &data)
        } else {
            egui::ColorImage::from_rgba_unmultiplied(size, &data)
        })
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Error, Event, Receiver, Sender, Value, codec};
    use std::{path::PathBuf, process::Stdio, time::Duration};
    use tokio::{
        io::{self, AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        process::{Child, ChildStdin, ChildStdout, Command},
        sync::oneshot,
        task::spawn_blocking,
        time::{Instant, timeout, timeout_at},
    };

    // Outer safety net for host/runtime.rs: the first native prompt can
    // arrive up to 12 s into boot, then extend the entry deadline once by
    // 110 s. Quiet boots still fail at 12 s in the host, partial packets at IO.
    const STARTUP: Duration = Duration::from_secs(125);
    const IO: Duration = Duration::from_secs(5);
    // Leave the host time to observe forcible cleanup within its 3 s wait.
    const GRACE: Duration = Duration::from_secs(2);

    pub(super) async fn launch(path: PathBuf, boot: Value, input: Receiver<Value>, output: Sender<Event>) -> Result<(), Error> {
        // Dropping/aborting the caller drops live. The separate owner stays
        // alive to kill AND wait for its child, including during a stuck write.
        let (live, mut cancelled) = oneshot::channel::<()>();
        let owner = tokio::spawn(async move {
            if !path.is_absolute() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                return Err(Error::Unavailable);
            }
            let prepare = spawn_blocking(move || Ok::<_, Error>((codec::size(&boot)?, codec::line(&boot)?)));
            let (size, initial) = tokio::select! {
                biased;
                _ = &mut cancelled => return Err(Error::Cancelled),
                _ = output.closed() => return Ok(()),
                result = prepare => result.map_err(|_| Error::Command)??,
            };
            // start-host execs bwrap --unshare-all --die-with-parent. No
            // plugin-controlled command, inherited environment or stderr.
            let mut child = Command::new("/bin/sh")
                .arg(path)
                .current_dir("/")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("LANG", "C.UTF-8")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|_| Error::Unavailable)?;
            let result = tokio::select! {
                biased;
                _ = &mut cancelled => Err(Error::Cancelled),
                outcome = interact(&mut child, initial, size, input, &output) => outcome,
            };
            if child.id().is_some() {
                let _ = child.start_kill();
                child.wait().await.map_err(|_| Error::Exited)?;
            }
            result
        });
        let result = owner.await;
        drop(live);
        result.map_err(|_| Error::Exited)?
    }

    async fn interact(
        child: &mut Child,
        initial: Vec<u8>,
        size: [usize; 2],
        input: Receiver<Value>,
        output: &Sender<Event>,
    ) -> Result<(), Error> {
        let mut writer = child.stdin.take().ok_or(Error::Unavailable)?;
        let mut reader = BufReader::with_capacity(16 * 1024, child.stdout.take().ok_or(Error::Unavailable)?);
        // Both directions must keep making progress when a backend reply
        // crosses a large PNG. Never cancel a partial read to send a command.
        let requested = tokio::select! {
            biased;
            result = commands(&mut writer, initial, input, output) => match result {
                Ok(()) => true,
                Err(Error::Exited) => false,
                Err(error) => return Err(error),
            },
            status = child.wait() => return exit_result(status, false),
            result = receive(&mut reader, size, output) => match result {
                Err(Error::Exited) => false,
                other => return other,
            },
        };
        // Pipe EOF may precede waitpid. Reap within the same close budget
        // before the owner forcibly kills a still-running helper.
        timeout(GRACE, dispose(child, writer, &mut reader, requested))
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn commands(
        writer: &mut ChildStdin,
        initial: Vec<u8>,
        mut input: Receiver<Value>,
        output: &Sender<Event>,
    ) -> Result<(), Error> {
        async fn send(writer: &mut ChildStdin, bytes: Vec<u8>) -> Result<(), Error> {
            timeout(IO, writer.write_all(&bytes))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(|_| Error::Exited)
        }
        send(writer, initial).await?;
        loop {
            let cmd = tokio::select! {
                biased;
                _ = output.closed() => return Ok(()),
                command = input.recv() => match command {
                    None => return Ok(()),
                    Some(value) => value,
                },
            };
            match cmd["action"].as_str() {
                Some("dispose") => return Ok(()),
                Some("reply" | "emit" | "visible" | "key" | "pointer" | "input" | "update" | "bridge") => {
                    send(writer, codec::line(&cmd)?).await?
                }
                _ => return Err(Error::Command),
            }
        }
    }

    fn exit_result(status: io::Result<std::process::ExitStatus>, sent: bool) -> Result<(), Error> {
        match status.ok().and_then(|s| s.code()) {
            Some(0) if sent => Ok(()),
            Some(code @ 72..=75) => Err(Error::Bridge(code as u8)),
            _ => Err(Error::Exited),
        }
    }

    async fn dispose(
        child: &mut Child, mut writer: ChildStdin, reader: &mut BufReader<ChildStdout>, requested: bool,
    ) -> Result<(), Error> {
        // A renderer blocked in send(frame) cannot reach its input handler
        // until we drain stdout. Discard even incomplete packets without
        // allocating images or depending on space in the host event queue.
        let finish = async {
            let sent = requested && writer.write_all(b"{\"action\":\"dispose\"}\n").await.is_ok();
            drop(writer);
            exit_result(child.wait().await, sent)
        };
        tokio::pin!(finish);
        let mut sink = io::sink();
        tokio::select! {
            result = &mut finish => result,
            _ = io::copy(reader, &mut sink) => finish.await,
        }
    }

    async fn packet<R: AsyncBufRead + Unpin>(reader: &mut R, line: &mut Vec<u8>, size: [usize; 2]) -> Result<Event, Error> {
        // Time out partial packets, never a quiet already-rendered page.
        if reader.fill_buf().await.map_err(|_| Error::Exited)?.is_empty() {
            return Err(Error::Exited);
        }
        timeout(IO, async {
            line.clear();
            let mut capped = (&mut *reader).take(codec::MAX_HEADER as u64 + 1);
            capped.read_until(b'\n', line).await.map_err(|_| Error::Protocol)?;
            match codec::header(line)? {
                codec::Header::Message(value) => Ok(Event::Message(value)),
                codec::Header::Frame(n) => {
                    let mut png = vec![0; n];
                    reader.read_exact(&mut png).await.map_err(|_| Error::Protocol)?;
                    // One outstanding decode per renderer. Even on a
                    // current-thread runtime no UI thread decodes pixels.
                    let pixels = spawn_blocking(move || codec::decode(&png, size))
                        .await
                        .map_err(|_| Error::Frame)??;
                    Ok(Event::Frame(pixels))
                }
            }
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    async fn receive<R: AsyncBufRead + Unpin>(reader: &mut R, size: [usize; 2], output: &Sender<Event>) -> Result<(), Error> {
        let first_frame = Instant::now() + STARTUP;
        let mut ready = false;
        let mut line = Vec::with_capacity(512);
        let (mut since, mut messages, mut frames, mut bytes) = (Instant::now(), 0, 0, 0);
        loop {
            let next = packet(reader, &mut line, size);
            let event = if ready {
                next.await?
            } else {
                timeout_at(first_frame, next).await.map_err(|_| Error::Timeout)??
            };
            if since.elapsed() >= Duration::from_secs(1) {
                (since, messages, frames, bytes) = (Instant::now(), 0, 0, 0);
            }
            match &event {
                Event::Frame(_) => {
                    ready = true;
                    frames += 1;
                }
                Event::Message(_) => {
                    messages += 1;
                    bytes += line.len();
                }
            }
            // Well above the bridge's 30 Hz dirty-page coalescing, while
            // bounding tiny-message floods and very large repeated posts.
            if frames > 64 || messages > 512 || bytes > 8 * 1024 * 1024 {
                return Err(Error::Protocol);
            }
            if timeout(IO, output.send(event)).await.map_err(|_| Error::Timeout)?.is_err() {
                // The writer notices output.closed() between complete
                // commands. Drain while any in-flight write finishes.
                let _ = io::copy(reader, &mut io::sink()).await;
                return Err(Error::Exited);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
    use serde_json::json;

    const SIZE: [usize; 2] = [260, 200];

    fn boot() -> Value {
        json!({
            "action":"boot", "width":SIZE[0], "height":SIZE[1],
            "data":{"name":"Test","language":"schinese","source":"export default () => ({content: window.React.createElement('button', null, '测试')});\n"}
        })
    }

    fn png(alpha: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        let (pixel, kind) = if alpha {
            (&[20, 40, 80, 128][..], ExtendedColorType::Rgba8)
        } else {
            (&[20, 40, 80][..], ExtendedColorType::Rgb8)
        };
        PngEncoder::new(&mut bytes)
            .write_image(&pixel.repeat(SIZE[0] * SIZE[1]), SIZE[0] as u32, SIZE[1] as u32, kind)
            .unwrap();
        bytes
    }

    #[test]
    fn boot_enforces_bridge_bounds_and_json_wire_size() {
        let mut value = boot();
        assert_eq!(codec::size(&value), Ok(SIZE));
        value["width"] = json!(1920);
        value["height"] = json!(1200);
        assert_eq!(codec::size(&value), Ok([1920, 1200]));
        for (field, bad) in [
            ("action", json!("reply")),
            ("data", json!({})),
            ("width", json!(259)),
            ("height", json!(199)),
            ("width", json!(1921)),
            ("height", json!(1201)),
            ("width", json!(260.5)),
            ("height", json!("200")),
        ] {
            let mut value = boot();
            value[field] = bad;
            assert_eq!(codec::size(&value), Err(Error::Command));
        }
        value["data"]["source"] = json!("\"\n{\"action\":\"dispose\"}\n\u{2028}");
        let encoded = codec::line(&value).unwrap();
        assert_eq!(encoded.iter().filter(|&&c| c == b'\n').count(), 1);
        assert_eq!(serde_json::from_slice::<Value>(&encoded).unwrap(), value);
        value["data"]["source"] = json!("\0".repeat(1_400_000));
        assert_eq!(codec::line(&value).err(), Some(Error::Command));
    }

    #[test]
    fn only_complete_bounded_headers_enter_the_wire() {
        for bad in [
            "[]\n",
            "}\n",
            r#"{"type":"back"}"#,
            "{\"type\":\"dirty\"}\n",
            "{\"type\":\"frame\",\"bytes\":0}\n",
            "{\"type\":\"frame\",\"bytes\":-1}\n",
            "{\"type\":\"frame\",\"bytes\":1.5}\n",
            "{\"type\":\"frame\",\"bytes\":\"1\"}\n",
            "{\"type\":\"frame\",\"bytes\":6291457}\n",
            "{\"type\":\"frame\",\"bytes\":1,\"other\":1}\n",
        ] {
            assert_eq!(codec::header(bad.as_bytes()).err(), Some(Error::Protocol));
        }
        assert!(matches!(
            codec::header(b"{\"type\":\"frame\",\"bytes\":6291456}\n"),
            Ok(codec::Header::Frame(codec::MAX_PNG))
        ));
        assert!(matches!(codec::header(b"{\"type\":\"call\",\"id\":5}\n"), Ok(codec::Header::Message(v)) if v["id"] == 5));
        assert_eq!(
            codec::header(&vec![b'\n'; codec::MAX_HEADER + 1]).err(),
            Some(Error::Protocol)
        );
    }

    #[test]
    fn unicode_expansion_is_not_an_unbounded_ascii_allowance() {
        let warning = |message: String| format!("{{\"type\":\"warning\",\"message\":\"{message}\"}}\n");
        let expanded = warning(r"\ud83d\ude00".repeat(20_000));
        assert!(matches!(codec::header(expanded.as_bytes()), Ok(codec::Header::Message(_))));
        let excessive = warning("x".repeat(192 * 1024));
        assert_eq!(codec::header(excessive.as_bytes()).err(), Some(Error::Protocol));
    }

    #[test]
    fn decode_matches_size_color_and_complete_single_png() {
        for alpha in [false, true] {
            let png = png(alpha);
            let pixels = codec::decode(&png, SIZE).unwrap();
            assert_eq!(pixels.size, SIZE);
            let a = if alpha { 128 } else { 255 };
            assert_eq!(pixels.pixels[0], egui::Color32::from_rgba_unmultiplied(20, 40, 80, a));
            assert!(codec::decode(&png, [261, 200]).is_err());
            assert!(codec::decode(&png[..png.len() - 1], SIZE).is_err());
            assert!(codec::decode(&png.repeat(2), SIZE).is_err());
            for range in [0..8, 16..20, 24..29, 33..37] {
                let mut corrupt = png.clone();
                corrupt[range].fill(0xff);
                assert_eq!(codec::decode(&corrupt, SIZE).err(), Some(Error::Frame));
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn unsupported_platform_never_spawns() {
        let (_, input) = tokio::sync::mpsc::channel(1);
        let (output, _) = tokio::sync::mpsc::channel(1);
        assert_eq!(run(boot(), input, output).await, Err(Error::Unsupported));
    }

    #[cfg(target_os = "linux")]
    mod pipes {
        use super::*;
        use std::{fs, path::Path, time::Duration};
        use tempfile::TempDir;
        use tokio::{
            sync::mpsc,
            task::JoinHandle,
            time::{sleep, timeout},
        };

        type Owner = JoinHandle<Result<(), Error>>;
        const WAIT: Duration = Duration::from_secs(8);

        fn fake(body: &str) -> (TempDir, Sender<Value>, Receiver<Event>, Owner) {
            let tmp = tempfile::tempdir().unwrap();
            let script = tmp.path().join("test host $' no expansion");
            let setup = r#"set -eu
dir=$(dirname -- "$0")
printf '%s\n' "$$" > "$dir/pid"
IFS= read -r first
printf '%s\n' "$first" > "$dir/boot"
printf '{"type":"mounted"}\n'
"#;
            fs::write(&script, format!("{setup}{body}")).unwrap();
            let (tx, input) = mpsc::channel(2);
            let (output, rx) = mpsc::channel(1);
            let task = tokio::spawn(linux::launch(script, boot(), input, output));
            (tmp, tx, rx, task)
        }

        fn pid_path(tmp: &TempDir) -> std::path::PathBuf {
            let pid: u32 = fs::read_to_string(tmp.path().join("pid")).unwrap().trim().parse().unwrap();
            Path::new("/proc").join(pid.to_string())
        }

        async fn mounted(rx: &mut Receiver<Event>) {
            let msg = timeout(WAIT, rx.recv()).await.unwrap();
            assert!(matches!(msg, Some(Event::Message(v)) if v["type"] == "mounted"));
        }

        async fn completed(owner: Owner, tmp: &TempDir) -> Result<(), Error> {
            let outcome = timeout(WAIT, owner).await.unwrap().unwrap();
            assert!(!pid_path(tmp).exists(), "unreaped renderer");
            outcome
        }

        fn command(tmp: &TempDir, name: &str) -> Value {
            serde_json::from_slice(&fs::read(tmp.path().join(name)).unwrap()).unwrap()
        }

        #[tokio::test]
        async fn binary_frame_and_commands_share_no_line_boundaries() {
            let (tmp, tx, mut rx, owner) = fake(
                r#"
IFS= read -r line
printf '%s\n' "$line" > "$dir/key"
cat "$dir/frame"
printf '{"type":"back"}\n'
IFS= read -r line
printf '%s\n' "$line" > "$dir/end"
"#,
            );
            mounted(&mut rx).await;
            let png = png(true);
            let mut packet = codec::line(&json!({"type":"frame","bytes":png.len()})).unwrap();
            packet.extend_from_slice(&png);
            fs::write(tmp.path().join("frame"), packet).unwrap();
            let key = json!({"action":"key","data":"back\n$HOME"});
            tx.send(key.clone()).await.unwrap();
            assert!(matches!(timeout(WAIT,rx.recv()).await.unwrap(), Some(Event::Frame(image)) if image.size == SIZE));
            assert!(matches!(timeout(WAIT,rx.recv()).await.unwrap(), Some(Event::Message(v)) if v["type"] == "back"));
            drop(tx);
            completed(owner, &tmp).await.unwrap();
            assert_eq!(command(&tmp, "boot"), boot());
            assert_eq!(command(&tmp, "key"), key);
            assert_eq!(command(&tmp, "end"), json!({"action":"dispose"}));
        }

        #[tokio::test]
        async fn shutdown_drains_a_flood_even_with_a_full_event_queue() {
            let (tmp, tx, rx, owner) = fake(
                r#"
printf '{"type":"warning"}\n'
dd if=/dev/zero bs=65536 count=32 2>/dev/null
IFS= read -r line
printf '%s\n' "$line" > "$dir/end"
dd if=/dev/zero bs=65536 count=32 2>/dev/null
"#,
            );
            timeout(WAIT, async {
                while rx.is_empty() {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            drop(tx);
            completed(owner, &tmp).await.unwrap();
            assert_eq!(command(&tmp, "end"), json!({"action":"dispose"}));
            drop(rx);
        }

        #[tokio::test]
        async fn output_disconnection_also_disposes() {
            let (tmp, _tx, mut rx, owner) = fake(
                r#"
IFS= read -r line
printf '%s\n' "$line" > "$dir/end"
"#,
            );
            mounted(&mut rx).await;
            drop(rx);
            completed(owner, &tmp).await.unwrap();
            assert_eq!(command(&tmp, "end"), json!({"action":"dispose"}));
        }

        #[tokio::test]
        async fn bridge_exit_is_scoped_to_fixed_codes_before_and_after_disposal() {
            for code in [1, 71, 72, 73, 74, 75, 76] {
                let (tmp, tx, mut rx, owner) = fake(&format!("IFS= read -r end\nexit {code}\n"));
                mounted(&mut rx).await;
                drop(tx);
                let expected = if (72..=75).contains(&code) { Error::Bridge(code) } else { Error::Exited };
                assert_eq!(completed(owner, &tmp).await, Err(expected));
            }
            // Closing stdout before exit must not race an eager SIGKILL.
            for (body, expected) in [
                ("exec 1>&-\nIFS= read -r end || :\nexit 74\n", Error::Bridge(74)),
                ("exec 1>&-\nIFS= read -r end || :\nexit 0\n", Error::Exited),
            ] {
                let (tmp, _tx, mut rx, owner) = fake(body);
                mounted(&mut rx).await;
                assert_eq!(completed(owner, &tmp).await, Err(expected));
            }
        }

        #[tokio::test]
        async fn abort_reaps_the_child_without_requiring_channel_shutdown() {
            let (tmp, _tx, mut rx, owner) = fake("IFS= read -r line\n");
            mounted(&mut rx).await;
            let pid = pid_path(&tmp);
            assert!(pid.exists());
            owner.abort();
            assert!(owner.await.unwrap_err().is_cancelled());
            timeout(WAIT, async {
                while pid.exists() {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }

        #[tokio::test]
        async fn timeout_and_bad_frame_force_a_waited_exit() {
            let stalled = async {
                let (tmp, tx, mut rx, owner) = fake(
                    r#"
mkfifo "$dir/block"
IFS= read -r line
printf '%s\n' "$line" > "$dir/end"
IFS= read -r line < "$dir/block"
"#,
                );
                mounted(&mut rx).await;
                drop(tx);
                assert_eq!(completed(owner, &tmp).await, Err(Error::Timeout));
                assert_eq!(command(&tmp, "end"), json!({"action":"dispose"}));
            };
            let partial = async {
                let (tmp, _tx, mut rx, owner) = fake("printf '{\"type\":\"frame\",\"bytes\":2}\\nx'\nIFS= read -r line\n");
                mounted(&mut rx).await;
                assert_eq!(completed(owner, &tmp).await, Err(Error::Timeout));
            };
            let corrupt = async {
                let (tmp, _tx, mut rx, owner) = fake("printf '{\"type\":\"frame\",\"bytes\":2}\\nxx'\nIFS= read -r line\n");
                mounted(&mut rx).await;
                assert_eq!(completed(owner, &tmp).await, Err(Error::Frame));
            };
            tokio::join!(stalled, partial, corrupt);
        }

        #[tokio::test]
        #[ignore = "requires packaged libexec/decky/start-host adjacent to the test binary"]
        async fn packaged_isolated_webkit_with_synthetic_module() {
            let (tx, input) = mpsc::channel(4);
            let (output, mut rx) = mpsc::channel(2);
            let task = tokio::spawn(run(boot(), input, output));
            let interaction = async {
                let (mut mounted, mut rendered) = (false, false);
                while let Some(event) = rx.recv().await {
                    match event {
                        Event::Frame(img) => {
                            assert_eq!(img.size, SIZE);
                            assert!(img.pixels.iter().any(|p| *p != img.pixels[0]));
                            if !rendered {
                                rendered = true;
                                tx.send(json!({"action":"key","data":"back"})).await.unwrap();
                            }
                        }
                        Event::Message(v) if v["type"] == "mounted" => mounted = true,
                        Event::Message(v) if v["type"] == "back" => return mounted && rendered,
                        Event::Message(v) if v["type"] == "error" => return false,
                        _ => {}
                    }
                }
                false
            };
            let passed = timeout(Duration::from_secs(45), interaction).await.unwrap_or(false);
            drop(tx);
            timeout(WAIT, task).await.unwrap().unwrap().unwrap();
            assert!(passed, "expected mounted, nonblank frame and back");
        }
    }
}
