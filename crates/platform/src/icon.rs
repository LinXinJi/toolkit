//! 从可执行文件里提取图标（Windows GDI）。
//!
//! 流程：`SHGetFileInfoW` 拿到 `HICON` → `GetIconInfo` 拆出彩色位图 →
//! `GetDIBits` 取 32bpp BGRA → **预乘到深色背景** → 写成一个 BMP 文件。
//!
//! 三个刻意的取舍：
//! 1. 不引 PNG 编码库：WebView2/浏览器都能直接显示 BMP，一步省掉整个压缩管线
//! 2. **把 alpha 预乘到我们的深色底**：BMP 的 alpha 通道浏览器常常不认，
//!    不预乘就会出现"图标周围一圈黑框"
//! 3. 提取失败一律返回 None，绝不因为某个文件的图标有问题就中断扫描

/// 提取结果：一个完整的 .bmp 文件字节
#[cfg(windows)]
pub fn extract_bmp(path: &std::path::Path, size: u32) -> Option<Vec<u8>> {
    imp::extract_bmp(path, size)
}

#[cfg(not(windows))]
pub fn extract_bmp(_path: &std::path::Path, _size: u32) -> Option<Vec<u8>> {
    None
}

pub const SUPPORTED: bool = cfg!(windows);

#[cfg(windows)]
mod imp {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    type Hicon = isize;
    type Hbitmap = isize;
    type Hdc = isize;

    const SHGFI_ICON: u32 = 0x0000_0100;
    const SHGFI_LARGEICON: u32 = 0x0000_0000;
    const SHGFI_SMALLICON: u32 = 0x0000_0001;
    const DIB_RGB_COLORS: u32 = 0;
    const BI_RGB: u32 = 0;

    /// 深色主题背景（和 ui/src/styles.css 的 --bg 一致）
    const BG: [u8; 3] = [0x14, 0x16, 0x1a];

    #[repr(C)]
    struct ShFileInfoW {
        h_icon: Hicon,
        i_icon: i32,
        attributes: u32,
        display_name: [u16; 260],
        type_name: [u16; 80],
    }

    #[repr(C)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: Hbitmap,
        hbm_color: Hbitmap,
    }

    #[repr(C)]
    struct Bitmap {
        bm_type: i32,
        bm_width: i32,
        bm_height: i32,
        bm_width_bytes: i32,
        bm_planes: u16,
        bm_bits_pixel: u16,
        bm_bits: *mut u8,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels: i32,
        bi_y_pels: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetFileInfoW(
            path: *const u16,
            attrs: u32,
            info: *mut ShFileInfoW,
            info_size: u32,
            flags: u32,
        ) -> usize;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn DestroyIcon(icon: Hicon) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetIconInfo(icon: Hicon, info: *mut IconInfo) -> i32;
        fn GetObjectW(obj: isize, size: i32, out: *mut u8) -> i32;
        fn GetDIBits(
            dc: Hdc,
            bmp: Hbitmap,
            start: u32,
            lines: u32,
            bits: *mut u8,
            info: *mut BitmapInfoHeader,
            usage: u32,
        ) -> i32;
        fn DeleteObject(obj: isize) -> i32;
        fn CreateCompatibleDC(dc: Hdc) -> Hdc;
        fn DeleteDC(dc: Hdc) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut u8, coinit: u32) -> i32;
        fn CoUninitialize();
    }

    /// 0x2 = COINIT_APARTMENTTHREADED
    const COINIT_APARTMENTTHREADED: u32 = 0x2;

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn extract_bmp(path: &std::path::Path, size: u32) -> Option<Vec<u8>> {
        if !path.exists() {
            return None;
        }
        // shell 的图标接口依赖 COM；S_FALSE(1)/RPC_E_CHANGED_MODE 都算可用
        let hr = unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED) };
        let need_uninit = hr >= 0;

        let out = extract_inner(path, size);

        if need_uninit {
            unsafe { CoUninitialize() };
        }
        out
    }

    fn extract_inner(path: &std::path::Path, size: u32) -> Option<Vec<u8>> {
        let w = wide(path.as_os_str());
        let mut info = ShFileInfoW {
            h_icon: 0,
            i_icon: 0,
            attributes: 0,
            display_name: [0; 260],
            type_name: [0; 80],
        };
        let flags = SHGFI_ICON
            | if size <= 16 {
                SHGFI_SMALLICON
            } else {
                SHGFI_LARGEICON
            };
        let ok = unsafe {
            SHGetFileInfoW(
                w.as_ptr(),
                0,
                &mut info,
                std::mem::size_of::<ShFileInfoW>() as u32,
                flags,
            )
        };
        if ok == 0 || info.h_icon == 0 {
            return None;
        }

        let bmp = icon_to_bmp(info.h_icon);
        // SAFETY: 只销毁我们自己刚拿到的 HICON，且只销毁一次
        unsafe { DestroyIcon(info.h_icon) };
        bmp
    }

    /// 把一个 HICON 转成 BMP 字节。每个 Win32 调用都用独立的 `unsafe` 块包住，
    /// 这样审计时能一眼看出"哪一步在碰裸句柄"。
    fn icon_to_bmp(icon: Hicon) -> Option<Vec<u8>> {
        let mut ii = IconInfo {
            f_icon: 0,
            x_hotspot: 0,
            y_hotspot: 0,
            hbm_mask: 0,
            hbm_color: 0,
        };
        // SAFETY: ii 已初始化为完整默认值，句柄来自调用方传入的有效 HICON
        if unsafe { GetIconInfo(icon, &mut ii) } == 0 {
            return None;
        }
        // 单色图标没有彩色位图，直接放弃（交给界面用类型徽标兜底）
        if ii.hbm_color == 0 {
            if ii.hbm_mask != 0 {
                // SAFETY: hbm_mask 由 GetIconInfo 填出，是本函数独占的句柄
                unsafe { DeleteObject(ii.hbm_mask) };
            }
            return None;
        }

        let mut bm = Bitmap {
            bm_type: 0,
            bm_width: 0,
            bm_height: 0,
            bm_width_bytes: 0,
            bm_planes: 0,
            bm_bits_pixel: 0,
            bm_bits: std::ptr::null_mut(),
        };
        // SAFETY: bm 是与之匹配的 Bitmap 布局；size 传的是同一个结构体大小
        let got = unsafe {
            GetObjectW(
                ii.hbm_color,
                std::mem::size_of::<Bitmap>() as i32,
                &mut bm as *mut Bitmap as *mut u8,
            )
        };
        if got == 0 || bm.bm_width <= 0 || bm.bm_height <= 0 {
            // SAFETY: 两个句柄都来自 GetIconInfo，由本函数负责释放
            unsafe {
                DeleteObject(ii.hbm_color);
                DeleteObject(ii.hbm_mask);
            }
            return None;
        }
        let (width, height) = (bm.bm_width, bm.bm_height);

        let mut header = BitmapInfoHeader {
            bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
            bi_width: width,
            bi_height: height, // 正数 = bottom-up，正好是 BMP 的存储顺序
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: BI_RGB,
            bi_size_image: (width * height * 4) as u32,
            bi_x_pels: 0,
            bi_y_pels: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        };

        let mut pixels = vec![0u8; (width * height * 4) as usize];
        // SAFETY: 传 0 表示"与屏幕兼容"的内存 DC；pixels 容量按 width*height*4 分配
        let dc = unsafe { CreateCompatibleDC(0) };
        let lines = unsafe {
            GetDIBits(
                dc,
                ii.hbm_color,
                0,
                height as u32,
                pixels.as_mut_ptr(),
                &mut header,
                DIB_RGB_COLORS,
            )
        };
        // SAFETY: dc/hbm 都是本函数创建的，这里一次性归还
        unsafe {
            DeleteDC(dc);
            DeleteObject(ii.hbm_color);
            DeleteObject(ii.hbm_mask);
        }

        if lines == 0 {
            return None;
        }

        // BGRA → 预乘到深色底，并强制 alpha=255（BMP 的 alpha 常被浏览器忽略）
        for px in pixels.chunks_exact_mut(4) {
            let a = px[3] as u32;
            for i in 0..3 {
                let c = px[i] as u32;
                px[i] = ((c * a + BG[i] as u32 * (255 - a)) / 255) as u8;
            }
            px[3] = 255;
        }

        Some(build_bmp(&pixels, width as u32, height as u32))
    }

    fn build_bmp(pixels: &[u8], width: u32, height: u32) -> Vec<u8> {
        let data_len = pixels.len() as u32;
        let file_header = 14u32;
        let info_header = 40u32;
        let offset = file_header + info_header;
        let mut out = Vec::with_capacity((offset + data_len) as usize);

        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(offset + data_len).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // reserved
        out.extend_from_slice(&offset.to_le_bytes());

        out.extend_from_slice(&info_header.to_le_bytes());
        out.extend_from_slice(&(width as i32).to_le_bytes());
        out.extend_from_slice(&(height as i32).to_le_bytes()); // 正数：bottom-up
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bpp
        out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());

        out.extend_from_slice(pixels);
        out
    }
}

#[cfg(all(test, windows))]
mod tests {
    /// 对当前测试二进制提取图标：要么拿到合法 BMP，要么返回 None。
    /// 关键断言是「不 panic、不崩 GDI」，BMP 头对了就说明 GDI 链路通。
    #[test]
    fn extract_icon_from_own_binary() {
        let exe = std::env::current_exe().expect("取当前 exe 路径");
        match super::extract_bmp(&exe, 32) {
            Some(b) => {
                assert!(b.len() > 54, "至少要有 BMP 文件头+信息头");
                assert_eq!(&b[0..2], b"BM", "BMP 魔数");
                let width = i32::from_le_bytes([b[18], b[19], b[20], b[21]]);
                let height = i32::from_le_bytes([b[22], b[23], b[24], b[25]]);
                assert!(width > 0 && height > 0, "维度应有效: {width}x{height}");
                let bpp = u16::from_le_bytes([b[28], b[29]]);
                assert_eq!(bpp, 32, "应该是 32 位");
            }
            None => {
                // 测试二进制可能没图标；允许 None，但不允许崩
                eprintln!("测试二进制没有可提取的图标（可接受）");
            }
        }
    }

    #[test]
    fn missing_file_returns_none() {
        assert!(super::extract_bmp(std::path::Path::new(r"C:\nope\nope.exe"), 32).is_none());
    }
}
