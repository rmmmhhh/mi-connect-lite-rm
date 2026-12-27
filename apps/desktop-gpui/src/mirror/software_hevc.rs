//! Optional application-local libde265 decoder. All calls and picture borrows
//! stay on the decoder worker. No search of PATH or the working directory.
use super::{DecodedPicture, Nv12Frame};
use libloading::os::windows::Library;
use std::ffi::c_void;
type Ctx = *mut c_void;
type Img = *const c_void;

macro_rules! api {
    ($($name:ident: $ty:ty),+ $(,)?) => {
        struct Api { $($name: $ty,)+ _dll: Library }
        impl Api {
            fn open() -> Result<Self,String> {
                let mut file=std::env::current_exe().map_err(|e|e.to_string())?;
                file.set_file_name("libde265.dll");
                #[cfg(test)]
                if let Some(path)=std::env::var_os("MCL_HEVC_TEST_DLL"){file=path.into();}
                // SAFETY: absolute app-local module with System32 dependencies only.
                // Function signatures follow libde265 1.1.3 de265.h. Keep the DLL
                // loaded until the context and all worker threads are destroyed.
                unsafe {
                    let dll=Library::load_with_flags(file,0x800).map_err(|e|e.to_string())?;
                    Ok(Self { $($name:*dll.get::<$ty>(stringify!($name).as_bytes()).map_err(|e|e.to_string())?,)+ _dll:dll })
                }
            }
        }
    }
}
api! {
    de265_new_decoder:unsafe extern "C" fn()->Ctx,
    de265_free_decoder:unsafe extern "C" fn(Ctx)->i32,
    de265_start_worker_threads:unsafe extern "C" fn(Ctx,i32)->i32,
    de265_push_data:unsafe extern "C" fn(Ctx,*const u8,i32,i64,*mut c_void)->i32,
    de265_push_end_of_frame:unsafe extern "C" fn(Ctx),
    de265_decode:unsafe extern "C" fn(Ctx,*mut i32)->i32,
    de265_peek_next_picture:unsafe extern "C" fn(Ctx)->Img,
    de265_release_next_picture:unsafe extern "C" fn(Ctx),
    de265_get_image_width:unsafe extern "C" fn(Img,i32)->i32,
    de265_get_image_height:unsafe extern "C" fn(Img,i32)->i32,
    de265_get_chroma_format:unsafe extern "C" fn(Img)->i32,
    de265_get_bits_per_pixel:unsafe extern "C" fn(Img,i32)->i32,
    de265_get_image_plane:unsafe extern "C" fn(Img,i32,*mut i32)->*const u8,
}
pub(super) struct Software {
    api: Api,
    ctx: Ctx,
}
impl Drop for Software {
    fn drop(&mut self) {
        unsafe {
            (self.api.de265_free_decoder)(self.ctx);
        }
    }
}
impl Software {
    pub(super) fn available() -> bool {
        Api::open().is_ok()
    }
    pub(super) fn new() -> Result<Self, String> {
        let api = Api::open()?;
        unsafe {
            let ctx = (api.de265_new_decoder)();
            if ctx.is_null() {
                return Err("无法分配解码上下文".into());
            }
            let decoder = Self { api, ctx };
            let workers = std::thread::available_parallelism()
                .map_or(1, |v| v.get().saturating_sub(1).clamp(1, 4));
            if (decoder.api.de265_start_worker_threads)(ctx, workers as i32) != 0 {
                return Err("无法启动解码线程".into());
            }
            Ok(decoder)
        }
    }
    pub(super) fn decode(
        &mut self,
        au: &[u8],
        out: &mut Vec<DecodedPicture>,
    ) -> Result<(), String> {
        if au.is_empty() {
            return Ok(());
        }
        let len = i32::try_from(au.len()).map_err(|_| "视频帧过大")?;
        let a = &self.api;
        unsafe {
            let err = (a.de265_push_data)(self.ctx, au.as_ptr(), len, 0, std::ptr::null_mut());
            if err != 0 {
                return Err(format!("输入错误 {err}"));
            }
            (a.de265_push_end_of_frame)(self.ctx);
            for _ in 0..1024 {
                let mut more = 0;
                let code = (a.de265_decode)(self.ctx, &mut more);
                let before = out.len();
                loop {
                    let img = (a.de265_peek_next_picture)(self.ctx);
                    if img.is_null() {
                        break;
                    }
                    let frame = self.copy_picture(img);
                    (a.de265_release_next_picture)(self.ctx);
                    out.push(DecodedPicture::Cpu(frame?));
                }
                match code {
                    13 => return Ok(()),                 // waiting for next input
                    9 if out.len() > before => continue, // picture buffer drained
                    0 | 1000.. if more != 0 => continue,
                    0 | 1000.. => return Ok(()),
                    _ => return Err(format!("视频数据错误 {code}")),
                }
            }
        }
        Err("解码循环超限".into())
    }
    // SAFETY: img is owned by this live decoder until release_next_picture.
    unsafe fn copy_picture(&self, img: Img) -> Result<Nv12Frame, String> {
        unsafe {
            let a = &self.api;
            let w = (a.de265_get_image_width)(img, 0) as usize;
            let h = (a.de265_get_image_height)(img, 0) as usize;
            if !(2..=8192).contains(&w)
                || !(2..=8192).contains(&h)
                || !w.is_multiple_of(2)
                || !h.is_multiple_of(2)
                || w * h > 33554432
                || (a.de265_get_chroma_format)(img) != 1
            {
                return Err("不支持的视频尺寸或色度格式".into());
            }
            let mut y = vec![0; w * h];
            let mut uv = vec![0; w * h / 2];
            for channel in 0..3 {
                let (cols, rows) = if channel == 0 { (w, h) } else { (w / 2, h / 2) };
                let mut stride = 0;
                let plane = (a.de265_get_image_plane)(img, channel, &mut stride);
                let bits = (a.de265_get_bits_per_pixel)(img, channel);
                let bytes = if bits == 8 { 1 } else { 2 };
                if plane.is_null()
                    || !(8..=12).contains(&bits)
                    || stride < (cols * bytes) as i32
                    || (a.de265_get_image_width)(img, channel) as usize != cols
                    || (a.de265_get_image_height)(img, channel) as usize != rows
                {
                    return Err("无效的视频平面".into());
                }
                for row in 0..rows {
                    // Stride includes padding; only borrow the visible row.
                    let src =
                        std::slice::from_raw_parts(plane.add(row * stride as usize), cols * bytes);
                    if channel == 0 && bytes == 1 {
                        y[row * w..(row + 1) * w].copy_from_slice(src);
                        continue;
                    }
                    let dst = if channel == 0 { &mut y } else { &mut uv };
                    let step = if channel == 0 { 1 } else { 2 };
                    let offset = row * w + channel.saturating_sub(1).max(0) as usize;
                    for (x, p) in src.chunks_exact(bytes).enumerate() {
                        dst[offset + x * step] = if bytes == 1 {
                            p[0]
                        } else {
                            (u16::from_le_bytes([p[0], p[1]]) >> (bits - 8)) as u8
                        };
                    }
                }
            }
            Ok(Nv12Frame {
                width: w as u32,
                height: h as u32,
                y,
                uv,
                stride_y: w,
                stride_uv: w,
            })
        }
    }
}

#[cfg(test)]
#[test]
fn bundled_hevc_real_frames() {
    let Some(dir) = std::env::var_os("MCL_HEVC_SAMPLES") else {
        return;
    };
    for fmt in ["yuv420p", "yuv420p10le"] {
        let data = std::fs::read(std::path::Path::new(&dir).join(format!("{fmt}.hevc"))).unwrap();
        let mut sw = Software::new().unwrap();
        let mut frames = vec![];
        sw.decode(&data, &mut frames).unwrap();
        let DecodedPicture::Cpu(pic) = &frames[0] else {
            panic!("expected NV12")
        };
        assert_eq!((pic.width, pic.height), (128, 96));
        assert!(
            pic.y[0].abs_diff(81) < 4 && pic.uv[0].abs_diff(90) < 4 && pic.uv[1].abs_diff(240) < 4
        );
    }
}
