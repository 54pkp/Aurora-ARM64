//! HLS playlists (RFC 8216): the master list of quality variants and the
//! media playlists of segments. Steam's trailers use fMP4 segments with a
//! separate audio rendition.

#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub bandwidth: u64,
    /// URL of the separate audio playlist, if any.
    pub audio: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Media {
    pub init: Option<String>,
    /// (url, duration in seconds)
    pub segments: Vec<(String, f64)>,
}

/// Resolve a playlist URI against the playlist's own URL.
pub fn resolve(base: &str, uri: &str) -> String {
    // A relative reference can contain an absolute URL in its query.
    if uri.contains("://") && reqwest::Url::parse(uri).is_ok() {
        return uri.to_string();
    }
    if let Ok(b) = reqwest::Url::parse(base) {
        if let Ok(u) = b.join(uri) {
            return u.to_string();
        }
    }
    match base.rfind('/') {
        Some(i) => format!("{}/{}", &base[..i], uri),
        None => uri.to_string(),
    }
}

/// `KEY=value,KEY="quoted, value"` attribute lists.
fn attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().to_string();
        rest = &rest[eq + 1..];
        let value;
        if let Some(r) = rest.strip_prefix('"') {
            let end = r.find('"').unwrap_or(r.len());
            value = r[..end].to_string();
            rest = r.get(end + 1..).unwrap_or("");
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].to_string();
            rest = &rest[end..];
        }
        rest = rest.strip_prefix(',').unwrap_or(rest);
        out.push((key, value));
    }
    out
}

fn get<'a>(a: &'a [(String, String)], k: &str) -> Option<&'a str> {
    a.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str())
}

pub fn is_master(text: &str) -> bool {
    text.contains("#EXT-X-STREAM-INF")
}

const MAX_VARIANTS: usize = 64;
const MAX_SEGMENTS: usize = 5_000;
const MIN_EXTINF: f64 = 0.05;

/// Variants of a master playlist, smallest first.
pub fn parse_master(text: &str, base: &str) -> Vec<Variant> {
    let mut audio_groups: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if let Some(a) = line.strip_prefix("#EXT-X-MEDIA:") {
            let a = attrs(a);
            if get(&a, "TYPE") == Some("AUDIO") {
                if let (Some(g), Some(u)) = (get(&a, "GROUP-ID"), get(&a, "URI")) {
                    let default = get(&a, "DEFAULT") == Some("YES");
                    if default || !audio_groups.iter().any(|(gg, _)| gg == g) {
                        audio_groups.retain(|(gg, _)| gg != g);
                        audio_groups.push((g.to_string(), resolve(base, u)));
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut pending: Option<Vec<(String, String)>> = None;
    for line in text.lines().map(str::trim) {
        if let Some(a) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending = Some(attrs(a));
        } else if !line.is_empty() && !line.starts_with('#') {
            if let Some(a) = pending.take() {
                if out.len() >= MAX_VARIANTS {
                    break;
                }
                let (width, height) = get(&a, "RESOLUTION")
                    .and_then(|r| r.split_once('x'))
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .unwrap_or((0, 0));
                let audio = get(&a, "AUDIO").and_then(|g| audio_groups.iter().find(|(gg, _)| gg == g)).map(|(_, u)| u.clone());
                out.push(Variant { url: resolve(base, line), width, height, bandwidth: get(&a, "BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0), audio });
            }
        }
    }
    out.sort_by_key(|v| (v.height, v.bandwidth));
    out
}

pub fn parse_media(text: &str, base: &str) -> Media {
    let mut m = Media::default();
    let mut dur = None;
    for line in text.lines().map(str::trim) {
        if let Some(a) = line.strip_prefix("#EXT-X-MAP:") {
            m.init = get(&attrs(a), "URI").map(|u| resolve(base, u));
        } else if let Some(d) = line.strip_prefix("#EXTINF:") {
            dur = d.split(',').next().and_then(|d| d.trim().parse::<f64>().ok());
        } else if !line.is_empty() && !line.starts_with('#') {
            if m.segments.len() >= MAX_SEGMENTS {
                break;
            }
            let d = dur.take().filter(|v| v.is_finite()).map_or(MIN_EXTINF, |v| v.max(MIN_EXTINF));
            m.segments.push((resolve(base, line), d));
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: &str = r#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="audio",NAME="Default",AUTOSELECT=YES,DEFAULT=YES,URI="hls_264_4_audio.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=5800000,CODECS="avc1.640029,mp4a.40.2",RESOLUTION=1920x1080,FRAME-RATE=30,AUDIO="audio"
hls_264_0_video.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1000000,CODECS="avc1.640029,mp4a.40.2",RESOLUTION=640x360,FRAME-RATE=30,AUDIO="audio"
hls_264_3_video.m3u8
"#;

    #[test]
    fn master() {
        let v = parse_master(MASTER, "https://cdn/x/1/hls_264_master.m3u8");
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].width, v[0].height, v[0].bandwidth), (640, 360, 1_000_000));
        assert_eq!(v[0].url, "https://cdn/x/1/hls_264_3_video.m3u8");
        assert_eq!(v[1].audio.as_deref(), Some("https://cdn/x/1/hls_264_4_audio.m3u8"));
    }

    #[test]
    fn media() {
        let m = parse_media("#EXTM3U\n#EXT-X-MAP:URI=\"dash_h264/init-stream1.m4s\"\n#EXTINF:3,\ndash_h264/a.m4s\n#EXTINF:1.5\ndash_h264/b.m4s\n#EXT-X-ENDLIST\n", "https://cdn/x/v.m3u8");
        assert_eq!(m.init.as_deref(), Some("https://cdn/x/dash_h264/init-stream1.m4s"));
        assert_eq!(m.segments, vec![("https://cdn/x/dash_h264/a.m4s".to_string(), 3.0), ("https://cdn/x/dash_h264/b.m4s".to_string(), 1.5)]);
    }

    #[test]
    fn clamps_extinf_and_caps_segments() {
        let mut playlist = String::from("#EXTM3U\n#EXTINF:-5,\nseg0.m4s\n#EXTINF:0,\nseg1.m4s\n#EXTINF:NaN,\nseg2.m4s\n#EXTINF:inf,\nseg3.m4s\nseg4.m4s\n");
        for i in 5..5_100 {
            playlist.push_str(&format!("#EXTINF:1.0,\nseg{i}.m4s\n"));
        }
        let m = parse_media(&playlist, "https://cdn/x/v.m3u8");
        assert_eq!(m.segments.len(), 5_000);
        for (_, d) in &m.segments {
            assert!(d.is_finite() && *d >= 0.05, "bad segment duration {d}");
        }
    }

    #[test]
    fn quality_change_uses_the_selected_playlist_and_its_own_segment_timeline() {
        let text = "#EXTM3U\r\n\
#EXT-X-STREAM-INF:BANDWIDTH=5200000,RESOLUTION=1920x1080\r\n\
hd/index.m3u8\r\n\
#EXT-X-STREAM-INF:BANDWIDTH=950000,RESOLUTION=640x360\r\n\
sd/index.m3u8";
        let variants = parse_master(text, "https://fixtures.invalid/title/master.m3u8");
        let low = crate::pick_variant(&variants, 640);
        let high = crate::pick_variant(&variants, 1920);
        assert_eq!((low, high), (0, 1));
        assert_eq!(variants[low].url, "https://fixtures.invalid/title/sd/index.m3u8");
        assert_eq!(variants[high].url, "https://fixtures.invalid/title/hd/index.m3u8");

        let low_text = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n\
#EXTINF:2,\nfile-10.m4s\n#EXTINF:2,\nfile-11.m4s\n#EXT-X-ENDLIST";
        let high_text = "#EXTM3U\r\n#EXT-X-MAP:URI=\"init.mp4\"\r\n\
#EXTINF:1.25,\r\nfile-10.m4s\r\n#EXT-X-DISCONTINUITY\r\n\
#EXTINF:2.75,\r\nfile-42.m4s";
        let a = crate::Plan::from_media(parse_media(low_text, &variants[low].url));
        let b = crate::Plan::from_media(parse_media(high_text, &variants[high].url));
        assert_eq!((a.end(), b.end()), (4.0, 4.0));
        assert_eq!((a.segs.len(), b.segs.len()), (2, 2));
        assert_eq!(b.init_url(), "https://fixtures.invalid/title/hd/init.mp4");
        assert_eq!(b.segs[1].start, 1.25);
        assert_eq!(b.segs[1].dur, 2.75);
        assert_eq!(b.index_at(1.24), 0);
        assert_eq!(b.index_at(1.25), 1);
        assert_eq!(a.segs[a.index_at(1.25)].url, "https://fixtures.invalid/title/sd/file-10.m4s");
        assert_eq!(b.segs[b.index_at(1.25)].url, "https://fixtures.invalid/title/hd/file-42.m4s");
    }

    #[test]
    fn relative_variant_with_absolute_url_in_query_still_uses_master_base() {
        let playlist = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,RESOLUTION=640x360\n\
hd/index.m3u8?ref=https://marker.invalid/stream";
        let variants = parse_master(playlist, "https://fixtures.invalid/title/master.m3u8");
        assert_eq!(variants[0].url, "https://fixtures.invalid/title/hd/index.m3u8?ref=https://marker.invalid/stream");
    }

    #[test]
    fn media_segment_with_absolute_url_in_query_still_uses_selected_variant_base() {
        let playlist = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n\
#EXTINF:1.25,\nfile-10.m4s\n#EXT-X-DISCONTINUITY\n\
#EXTINF:2.75,\nfile-42.m4s?ref=https://marker.invalid/part";
        let plan = crate::Plan::from_media(parse_media(playlist, "https://fixtures.invalid/title/hd/index.m3u8"));
        assert_eq!(plan.end(), 4.0);
        assert_eq!(plan.segs[plan.index_at(1.25)].url, "https://fixtures.invalid/title/hd/file-42.m4s?ref=https://marker.invalid/part");
    }

    #[test]
    fn init_map_with_absolute_url_in_query_still_uses_variant_base() {
        let playlist = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4?ref=https://marker.invalid/init\"\n\
#EXTINF:1.25,\nfile-10.m4s\n#EXT-X-ENDLIST";
        let plan = crate::Plan::from_media(parse_media(playlist, "https://fixtures.invalid/title/hd/index.m3u8"));
        assert_eq!(plan.init_url(), "https://fixtures.invalid/title/hd/init.mp4?ref=https://marker.invalid/init");
    }

    #[test]
    fn absolute_segment_uri_is_not_rebased_and_simple_fallback_is_unchanged() {
        let absolute = "https://cdn.invalid/other/seg.m4s?ref=https://marker.invalid/source";
        assert_eq!(resolve("https://fixtures.invalid/title/hd/index.m3u8", absolute), absolute);
        assert_eq!(resolve("invalid_base/m/index.m3u8", "seg.m4s"), "invalid_base/m/seg.m4s");
        assert_eq!(
            resolve("https://fixtures.invalid/title/hd/index.m3u8", "//cdn.invalid/other/seg.m4s"),
            "https://cdn.invalid/other/seg.m4s"
        );
    }
}
