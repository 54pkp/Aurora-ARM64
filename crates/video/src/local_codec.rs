//! In-process H.264 Annex-B/AAC access-unit decoder for already-authorized
//! local bytes. No URL, executable, renderer, audio device, or filesystem API.
//! Construct and drop each decoder on its owning worker; publication and
//! generation/cancellation checks remain the caller's responsibility.

use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;

pub const MAX_ACCESS_UNIT: usize = 16 * 1024 * 1024;
const MAX_CONFIG: usize = 4096;
const MAX_DIM: u32 = 4096;
const MAX_PCM_FLOATS: usize = 131_072 * 2;
const NO_TS: i64 = i64::MIN;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    InvalidInput,
    InvalidOutput,
    Native(i32),
    Allocation,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("Compatible system H.264/AAC decoder unavailable"),
            Self::InvalidInput => f.write_str("Invalid or oversized local codec input"),
            Self::InvalidOutput => f.write_str("Invalid or oversized local codec output"),
            Self::Native(code) => write!(f, "Local codec rejected data ({code})"),
            Self::Allocation => f.write_str("Local codec allocation failed"),
        }
    }
}
impl std::error::Error for Error {}

#[derive(Debug, PartialEq, Eq)]
pub enum Send { Accepted, DrainFirst }

#[derive(Debug)]
pub enum Receive { Frame(Frame), NeedInput, End }

#[derive(Debug)]
pub enum Frame { Video(VideoFrame), Audio(AudioFrame) }

#[derive(Debug)]
pub struct VideoFrame {
    pub pts_us: Option<i64>,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug)]
pub struct AudioFrame {
    pub pts_us: Option<i64>,
    pub rate: u32,
    pub channels: u32,
    /// Stereo interleaved, normalized floating-point PCM, 48 kHz.
    pub pcm: Vec<f32>,
}

pub struct Decoder {
    #[cfg(aurora_local_codec)]
    handle: std::ptr::NonNull<std::ffi::c_void>,
    kind: u32,
    phase: Phase,
    _thread_affine: PhantomData<Rc<()>>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase { Active, Draining, Ended, Failed }

#[cfg(aurora_local_codec)]
mod ffi {
    use std::ffi::c_void;
    #[repr(C)]
    pub struct Output {
        pub pts_us: i64,
        pub width: u32,
        pub height: u32,
        pub samples: u32,
        pub bytes: usize,
        pub data: *const c_void,
    }
    unsafe extern "C" {
        pub fn aurora_codec_supported() -> i32;
        pub fn aurora_codec_open(kind: u32, data: *const u8, len: usize, err: *mut i32) -> *mut c_void;
        pub fn aurora_codec_close(handle: *mut c_void);
        pub fn aurora_codec_submit(handle: *mut c_void, data: *const u8, len: usize, pts: i64, dts: i64) -> i32;
        pub fn aurora_codec_finish(handle: *mut c_void) -> i32;
        pub fn aurora_codec_receive(handle: *mut c_void, output: *mut Output) -> i32;
        pub fn aurora_codec_flush(handle: *mut c_void) -> i32;
    }
}

pub fn supported() -> bool {
    #[cfg(aurora_local_codec)]
    // SAFETY: No Rust data or caller-controlled paths cross this call.
    { unsafe { ffi::aurora_codec_supported() == 1 } }
    #[cfg(not(aurora_local_codec))]
    { false }
}

impl Decoder {
    pub fn h264() -> Result<Self, Error> { Self::open(1, &[]) }
    pub fn aac(config: &[u8]) -> Result<Self, Error> {
        if !(2..=MAX_CONFIG).contains(&config.len()) { return Err(Error::InvalidInput); }
        Self::open(2, config)
    }

    fn open(kind: u32, config: &[u8]) -> Result<Self, Error> {
        #[cfg(aurora_local_codec)]
        {
            let mut code = 0;
            // SAFETY: shim copies configuration before returning; ownership of
            // a non-null handle transfers exclusively to this !Send/!Sync value.
            let handle = unsafe { ffi::aurora_codec_open(kind, config.as_ptr(), config.len(), &mut code) };
            let handle = std::ptr::NonNull::new(handle)
                .ok_or(if code == 0 { Error::Unsupported } else { Error::Native(code) })?;
            Ok(Self {handle, kind, phase: Phase::Active, _thread_affine: PhantomData})
        }
        #[cfg(not(aurora_local_codec))]
        { let _ = (kind, config); Err(Error::Unsupported) }
    }

    pub fn submit(&mut self, au: &[u8], pts_us: Option<i64>, dts_us: Option<i64>) -> Result<Send, Error> {
        if self.phase != Phase::Active || au.is_empty() || au.len() > MAX_ACCESS_UNIT
            || pts_us == Some(NO_TS) || dts_us == Some(NO_TS)
            || pts_us.is_some_and(|t| t.abs_diff(0) > MAX_TIMESTAMP)
            || dts_us.is_some_and(|t| t.abs_diff(0) > MAX_TIMESTAMP)
            || (self.kind == 1 && !annex_b_start(au))
        { return Err(Error::InvalidInput); }
        #[cfg(aurora_local_codec)]
        {
            // SAFETY: synchronous shim copies the AU into an owned padded packet.
            let code = unsafe { ffi::aurora_codec_submit(self.handle.as_ptr(), au.as_ptr(), au.len(), pts_us.unwrap_or(NO_TS), dts_us.unwrap_or(NO_TS)) };
            self.sent(code)
        }
        #[cfg(not(aurora_local_codec))]
        { Err(Error::Unsupported) }
    }

    #[cfg(aurora_local_codec)]
    fn sent(&mut self, status: i32) -> Result<Send, Error> {
        match status {
            0 => Ok(Send::Accepted),
            1 => Ok(Send::DrainFirst),
            err => { self.phase = Phase::Failed; Err(Error::Native(err)) }
        }
    }

    pub fn finish(&mut self) -> Result<Send, Error> {
        if self.phase == Phase::Draining || self.phase == Phase::Ended { return Ok(Send::Accepted); }
        if self.phase != Phase::Active { return Err(Error::InvalidInput); }
        #[cfg(aurora_local_codec)]
        {
            // SAFETY: handle is exclusively owned and live.
            let status = unsafe { ffi::aurora_codec_finish(self.handle.as_ptr()) };
            if self.sent(status)? == Send::Accepted {
                self.phase = Phase::Draining;
                Ok(Send::Accepted)
            } else { Ok(Send::DrainFirst) }
        }
        #[cfg(not(aurora_local_codec))]
        { Err(Error::Unsupported) }
    }

    pub fn receive(&mut self) -> Result<Receive, Error> {
        if self.phase == Phase::Ended { return Ok(Receive::End); }
        if self.phase == Phase::Failed { return Err(Error::InvalidInput); }
        #[cfg(aurora_local_codec)]
        {
            let mut out = ffi::Output { pts_us:NO_TS,width:0,height:0,samples:0,bytes:0,data:std::ptr::null() };
            // SAFETY: shim publishes a bounded owned buffer valid until the
            // next mutation/drop of this handle. Copy now, never return a view.
            match unsafe { ffi::aurora_codec_receive(self.handle.as_ptr(), &mut out) } {
                0 => {
                    let value = copy_output(self.kind, out).map(Receive::Frame);
                    if value.is_err() { self.phase = Phase::Failed; }
                    value
                }
                1 if self.phase == Phase::Active => Ok(Receive::NeedInput),
                2 => { self.phase = Phase::Ended; Ok(Receive::End) }
                code => { self.phase = Phase::Failed; Err(Error::Native(code)) }
            }
        }
        #[cfg(not(aurora_local_codec))]
        { Err(Error::Unsupported) }
    }

    /// Seek/reset: discard all buffered pictures and resampler delay. The
    /// caller must restart video at a keyframe with SPS/PPS and discard any
    /// previously published frames from the superseded worker generation.
    pub fn flush(&mut self) -> Result<(), Error> {
        #[cfg(aurora_local_codec)]
        {
            // SAFETY: the same exclusive live handle; no references escaped.
            let code = unsafe { ffi::aurora_codec_flush(self.handle.as_ptr()) };
            if code == 0 { self.phase = Phase::Active; Ok(()) }
            else { self.phase = Phase::Failed; Err(Error::Native(code)) }
        }
        #[cfg(not(aurora_local_codec))]
        { Err(Error::Unsupported) }
    }
}

#[cfg(aurora_local_codec)]
impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner; the shim frees before unloading libs.
        unsafe { ffi::aurora_codec_close(self.handle.as_ptr()) };
    }
}

// One year in signed microseconds, large enough for bounded local files,
// and comfortably within conversion/resampling arithmetic.
const MAX_TIMESTAMP: u64 = 365 * 24 * 3600 * 1_000_000;
fn annex_b_start(data: &[u8]) -> bool {
    let i = if data.starts_with(&[0,0,0,1]) { 4 }
        else if data.starts_with(&[0,0,1]) { 3 }
        else { return false };
    data.get(i).is_some_and(|b| b & 0x80 == 0 && b & 0x1f != 0)
}
fn video_bytes(w: u32, h: u32) -> Option<usize> {
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM { return None; }
    (w as usize).checked_mul(h as usize)?.checked_mul(4)
}
fn audio_floats(samples: u32) -> Option<usize> {
    let n = (samples as usize).checked_mul(2)?;
    (n > 0 && n <= MAX_PCM_FLOATS).then_some(n)
}

#[cfg(aurora_local_codec)]
fn copy_output(kind: u32, out: ffi::Output) -> Result<Frame, Error> {
    let pts_us = (out.pts_us != NO_TS).then_some(out.pts_us);
    if pts_us.is_some_and(|t| t.abs_diff(0) > MAX_TIMESTAMP) || out.data.is_null() {
        return Err(Error::InvalidOutput);
    }
    if kind == 1 {
        let n = video_bytes(out.width, out.height).ok_or(Error::InvalidOutput)?;
        if out.samples != 0 || out.bytes != n { return Err(Error::InvalidOutput); }
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
        // SAFETY: ABI promises exactly n initialized bytes within owned buffer.
        rgba.extend_from_slice(unsafe { std::slice::from_raw_parts(out.data.cast::<u8>(), n) });
        Ok(Frame::Video(VideoFrame { pts_us,width:out.width,height:out.height,rgba }))
    } else {
        let n = audio_floats(out.samples).ok_or(Error::InvalidOutput)?;
        if out.width != 0 || out.height != 0 || out.bytes != n * 4 || (out.data as usize) % std::mem::align_of::<f32>() != 0 {
            return Err(Error::InvalidOutput);
        }
        let mut pcm = Vec::new();
        pcm.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
        // SAFETY: bounded, aligned and initialized by swresample.
        pcm.extend_from_slice(unsafe { std::slice::from_raw_parts(out.data.cast::<f32>(), n) });
        if !pcm.iter().all(|v| v.is_finite()) { return Err(Error::InvalidOutput); }
        for v in &mut pcm { *v = v.clamp(-1.0, 1.0); }
        Ok(Frame::Audio(AudioFrame {pts_us,rate:48_000,channels:2,pcm}))
    }
}

#[cfg(all(test,aurora_codec_fixture))]
pub(crate) use tests::real::synthetic_gray_au;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_codec_input_output_limits() {
        assert!(annex_b_start(&[0,0,0,1,0x65,1]));
        for bad in [&[][..], &[0,0,0,1], &[0,0,1,0x80], &[0,0,1,0]] { assert!(!annex_b_start(bad)); }
        assert_eq!(video_bytes(4096,4096),Some(67_108_864));
        assert_eq!(video_bytes(4097,1),None);
        assert_eq!(video_bytes(0,1),None);
        assert_eq!(audio_floats(131_072),Some(262_144));
        assert_eq!(audio_floats(131_073),None);
        assert!(matches!(Decoder::aac(&[]), Err(Error::InvalidInput)));
    }
    // This test is only built when CI compiled the pinned source libraries.
    // It fails, rather than skipping, on missing libs or mismatched ABI.
    #[cfg(aurora_codec_fixture)]
    pub(super) mod real {
        use super::*;

        struct Bits { bytes: Vec<u8>, used: usize }
        impl Bits {
            fn new() -> Self { Self { bytes:Vec::new(),used:0 } }
            fn bit(&mut self, bit: u32) {
                if self.used % 8 == 0 { self.bytes.push(0); }
                if bit != 0 {
                    let idx=self.bytes.len()-1;
                    self.bytes[idx] |= 1 << (7-self.used%8);
                }
                self.used+=1;
            }
            fn put(&mut self, n:u32, value:u32) {
                for k in (0..n).rev() { self.bit((value>>k)&1); }
            }
            fn ue(&mut self, value:u32) {
                let n=value+1;
                let bits=32-n.leading_zeros();
                self.put(bits-1,0);
                self.put(bits,n);
            }
            fn align(&mut self) { while self.used % 8 != 0 {self.bit(0);} }
            fn nal(mut self, header:u8, out:&mut Vec<u8>) {
                self.bit(1);self.align();
                out.extend([0,0,0,1,header]);
                let mut zeros=0;
                for b in self.bytes {
                    if zeros>=2 && b<=3 {out.push(3);zeros=0;}
                    out.push(b);
                    zeros=if b==0 {zeros+1} else {0};
                }
            }
        }

        pub(crate) fn synthetic_gray_au() -> Vec<u8> {
            // Original baseline 16x16 mono-colour IDR, I_PCM macroblock.
            // No media input, encoder binary, file or third-party footage.
            let mut out=Vec::new();
            let mut s=Bits::new();
            s.put(8,66);s.put(8,0);s.put(8,10);
            s.ue(0);s.ue(0);s.ue(0);s.ue(0);s.ue(1);s.bit(0);
            s.ue(0);s.ue(0);s.bit(1);s.bit(1);s.bit(0);s.bit(0);
            s.nal(0x67,&mut out);
            let mut p=Bits::new();
            p.ue(0);p.ue(0);p.bit(0);p.bit(0);p.ue(0);
            p.ue(0);p.ue(0);p.bit(0);p.put(2,0);
            p.ue(0);p.ue(0);p.ue(0);p.bit(1);p.bit(0);p.bit(0);
            p.nal(0x68,&mut out);
            let mut i=Bits::new();
            i.ue(0);i.ue(2);i.ue(0);i.put(4,0);i.ue(0);i.put(4,0);
            i.bit(0);i.bit(0);i.ue(0);i.ue(1);
            i.ue(25);i.align();
            for _ in 0..256 {i.put(8,126);}
            for _ in 0..128 {i.put(8,128);}
            i.nal(0x65,&mut out);
            out
        }
        fn collect(d:&mut Decoder, out:&mut Vec<Frame>) -> bool {
            for _ in 0..32 {
                match d.receive().expect("real decoder receive") {
                    Receive::Frame(f)=>out.push(f),
                    Receive::NeedInput=>return false,
                    Receive::End=>return true,
                }
            }
            panic!("unbounded fixture decoder output")
        }
        fn decode(d:&mut Decoder, au:&[u8], pts:i64) -> Vec<Frame> {
            let mut out=Vec::new();
            assert_eq!(d.submit(au,Some(pts),Some(pts-50)).unwrap(),Send::Accepted);
            assert!(!collect(d,&mut out));
            for _ in 0..3 {
                match d.finish().unwrap() {
                    Send::Accepted=> {
                        assert!(collect(d,&mut out),"drain never reached EOF");
                        return out;
                    }
                    Send::DrainFirst=>assert!(!collect(d,&mut out)),
                }
            }
            panic!("flush packet not accepted")
        }

        #[test]
        fn real_h264_synthetic_rgba_pts_and_flush() {
            assert!(supported(),"pinned SDK decoder unavailable");
            let mut d=Decoder::h264().unwrap();
            let au=synthetic_gray_au();
            for pts in [12345,-2087] {
                let frames=decode(&mut d,&au,pts);
                assert_eq!(frames.len(),1);
                let Frame::Video(f)=&frames[0] else {panic!("expected RGBA")};
                assert_eq!((f.width,f.height,f.pts_us),(16,16,Some(pts)));
                assert_eq!(f.rgba.len(),16*16*4);
                assert!(f.rgba.chunks_exact(4).all(|p| p[3]==255&&
                    p[0].abs_diff(128)<=6 && p[1].abs_diff(128)<=6 && p[2].abs_diff(128)<=6));
                d.flush().unwrap();
            }
        }

        #[test]
        fn real_aac_silent_pcm_pts_and_flush() {
            assert!(supported(),"pinned SDK decoder unavailable");
            unsafe extern "C" {
                fn aurora_codec_test_aac(asc:*mut u8,asc_len:*mut usize,au:*mut u8,au_len:*mut usize)->i32;
            }
            let mut asc=[0u8;4096];let mut au=[0u8;4096];
            let (mut asc_len,mut au_len)=(asc.len(),au.len());
            // SAFETY: test-only shim writes no more than supplied capacities.
            assert_eq!(unsafe {aurora_codec_test_aac(asc.as_mut_ptr(),&mut asc_len,au.as_mut_ptr(),&mut au_len)},0);
            let mut d=Decoder::aac(&asc[..asc_len]).unwrap();
            for pts in [5000,100000] {
                let frames=decode(&mut d,&au[..au_len],pts);
                assert!(!frames.is_empty());
                let mut samples=0;
                for (idx,f) in frames.iter().enumerate() {
                    let Frame::Audio(f)=f else {panic!("expected PCM")};
                    if idx==0 {assert_eq!(f.pts_us,Some(pts));}
                    assert_eq!((f.rate,f.channels),(48000,2));
                    assert!(!f.pcm.is_empty() && f.pcm.len()%2==0);
                    assert!(f.pcm.iter().all(|x| x.abs()<0.001),"nonzero decoded silence");
                    samples+=f.pcm.len()/2;
                }
                assert!(samples>=960 && samples<=2048);
                d.flush().unwrap();
            }
        }
    }
}
