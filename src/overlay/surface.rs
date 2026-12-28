use super::*;
use std::cell::Cell;
use std::cell::RefCell;
use windows::Win32::Graphics::Direct2D::{
    Common::D2D1_GRADIENT_STOP, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, ID2D1LinearGradientBrush,
};
use windows::Win32::Graphics::DirectWrite::DWRITE_HIT_TEST_METRICS;
use windows::Win32::Graphics::Gdi::HDC;

// Limit retained DIB storage per visible region. Oversized cards still render.
const MAX_PIXELS: i64 = 1024 * 1024;

struct Bitmap {
    dc: HDC,
    bitmap: HGDIOBJ,
    previous: HGDIOBJ,
}

impl Bitmap {
    fn new(w: i32, h: i32) -> Result<Self> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(anyhow!("CreateCompatibleDC 失败"));
            }
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(b) => HGDIOBJ(b.0),
                Err(e) => {
                    let _ = DeleteDC(dc);
                    return Err(anyhow!("CreateDIBSection 失败：{e}"));
                }
            };
            let previous = SelectObject(dc, bitmap);
            if previous.is_invalid() {
                let _ = DeleteObject(bitmap);
                let _ = DeleteDC(dc);
                return Err(anyhow!("SelectObject 失败"));
            }
            Ok(Self {
                dc,
                bitmap,
                previous,
            })
        }
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

// Fields drop in declaration order. Release target-bound brushes and the
// target before deselecting the bitmap and destroying the memory DC.
/// Cached highlight gradient brush keyed by its RGB colour.
type GradientCache = RefCell<Option<((f32, f32, f32), ID2D1LinearGradientBrush)>>;

pub(super) struct Surface {
    gradient: GradientCache,
    ink: ID2D1SolidColorBrush,
    pub shadow: ID2D1SolidColorBrush,
    target: ID2D1DCRenderTarget,
    bitmap: Bitmap,
    size: (i32, i32),
}

impl std::ops::Deref for Surface {
    type Target = ID2D1DCRenderTarget;
    fn deref(&self) -> &Self::Target {
        &self.target
    }
}

impl Surface {
    fn new(factory: &ID2D1Factory, (w, h): (i32, i32)) -> Result<Self> {
        let bitmap = Bitmap::new(w, h)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.,
            dpiY: 96.,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        unsafe {
            let target = factory.CreateDCRenderTarget(&props)?;
            target.BindDC(
                bitmap.dc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                },
            )?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let ink = target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
            let shadow = target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
            Ok(Self {
                ink,
                gradient: RefCell::new(None),
                shadow,
                target,
                bitmap,
                size: (w, h),
            })
        }
    }

    // Only allocate a gradient for a surface actually showing timed lyrics.
    fn gradient(&self, rgb: (f32, f32, f32)) -> Option<ID2D1LinearGradientBrush> {
        if let Some((cached, brush)) = &*self.gradient.borrow()
            && *cached == rgb
        {
            return Some(brush.clone());
        }
        let brush = unsafe {
            let stops = self
                .CreateGradientStopCollection(
                    &[
                        D2D1_GRADIENT_STOP {
                            position: 0.,
                            color: color(rgb, 1.),
                        },
                        D2D1_GRADIENT_STOP {
                            position: 1.,
                            color: color(rgb, 0.),
                        },
                    ],
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                )
                .ok()?;
            self.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2::new(0., 0.),
                    endPoint: Vector2::new(1., 0.),
                },
                None,
                &stops,
            )
            .ok()?
        };
        *self.gradient.borrow_mut() = Some((rgb, brush.clone()));
        Some(brush)
    }

    pub fn highlight(
        &self,
        layout: &IDWriteTextLayout,
        x: f32,
        width: f32,
        cursor: crate::music::Cursor,
        alpha: f32,
        rgb: (f32, f32, f32),
    ) {
        unsafe {
            let (mut left, mut top, mut right, mut bottom) = (0., 0., 0., 0.);
            let mut hit = DWRITE_HIT_TEST_METRICS::default();
            if layout
                .HitTestTextPosition(cursor.start, false, &mut left, &mut top, &mut hit)
                .is_err()
                || layout
                    .HitTestTextPosition(cursor.end - 1, true, &mut right, &mut bottom, &mut hit)
                    .is_err()
                || top != bottom
                || hit.isTrimmed.as_bool()
            {
                return;
            }
            let Some(gradient) = self.gradient(rgb) else {
                return;
            };
            let edge = x + left + (right - left) * cursor.fraction;
            let band = (hit.height * 0.42).max(1.);
            let origin = Vector2::new(x, 0.);
            let clip = |y, end| D2D_RECT_F {
                left: x,
                top: y,
                right: x + width,
                bottom: end,
            };
            // Fill previous visual lines completely. Only the active line has a moving edge.
            if hit.top > 0. {
                self.PushAxisAlignedClip(&clip(0., hit.top), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                self.DrawTextLayout(
                    origin,
                    layout,
                    self.ink(color(rgb, alpha)),
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                self.PopAxisAlignedClip();
            }
            let direction = if right < left { -1. } else { 1. };
            gradient.SetOpacity(alpha);
            gradient.SetStartPoint(Vector2::new(edge - direction * band * 0.5, 0.));
            gradient.SetEndPoint(Vector2::new(edge + direction * band * 0.5, 0.));
            self.PushAxisAlignedClip(
                &clip(hit.top, hit.top + hit.height),
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
            self.DrawTextLayout(origin, layout, &gradient, D2D1_DRAW_TEXT_OPTIONS_NONE);
            self.PopAxisAlignedClip();
        }
    }

    // Use immediately. Each call recolors the same brush.
    pub fn ink(&self, color: D2D1_COLOR_F) -> &ID2D1SolidColorBrush {
        unsafe { self.ink.SetColor(&color) };
        &self.ink
    }

    fn draw(&self, draw: impl FnOnce(&Surface, f32, f32) -> Result<()>) -> Result<()> {
        unsafe {
            self.BeginDraw();
            self.Clear(Some(&D2D1_COLOR_F::default()));
            let result = draw(self, self.size.0 as f32, self.size.1 as f32);
            let end = self.EndDraw(None, None);
            result?;
            end.context("Direct2D EndDraw 失败")
        }
    }

    pub fn present(&self, win: &RegionWindow, alpha: f32) -> Result<()> {
        let (x, y, _, _) = win.last_rect;
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (alpha.clamp(0., 1.) * 255.).round() as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                win.hwnd,
                None,
                Some(&POINT { x, y }),
                Some(&SIZE {
                    cx: self.size.0,
                    cy: self.size.1,
                }),
                Some(self.bitmap.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .context("UpdateLayeredWindow 失败")
        }
    }
}

#[derive(Default)]
pub(super) struct SurfaceCache(Cell<Option<Surface>>);

impl SurfaceCache {
    pub fn clear(&self) {
        self.0.set(None);
    }

    // Return a surface to the cache only after a successful frame. On device
    // loss the next redraw will therefore start with a fresh target.
    pub fn paint(
        &self,
        factory: &ID2D1Factory,
        size: (i32, i32),
        draw: impl FnOnce(&Surface, f32, f32) -> Result<()>,
        present: impl FnOnce(&Surface) -> Result<()>,
    ) -> Result<()> {
        let surface = match self.0.take().filter(|s| s.size == size) {
            Some(s) => s,
            None => Surface::new(factory, size)?,
        };
        surface.draw(draw)?;
        present(&surface)?;
        if i64::from(size.0) * i64::from(size.1) <= MAX_PIXELS {
            self.0.set(Some(surface));
        }
        Ok(())
    }

    pub fn fade(
        &self,
        size: (i32, i32),
        present: impl FnOnce(&Surface) -> Result<()>,
    ) -> Option<Result<()>> {
        let surface = self.0.take()?;
        if surface.size != size {
            return None;
        }
        let result = present(&surface);
        if result.is_ok() {
            self.0.set(Some(surface));
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{BITMAP, GetObjectW, GetPixel};

    fn factory() -> ID2D1Factory {
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap() }
    }

    #[test]
    fn estimated_gradient_fills_wrapped_lines_in_order() -> Result<()> {
        let surface = Surface::new(&factory(), (240, 112))?;
        let layout = unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fmt = dw.CreateTextFormat(
                w!("Arial"),
                None,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                36.,
                w!("en-US"),
            )?;
            fmt.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 48., 38.)?;
            dw.CreateTextLayout(&wide("MMMM\nMMMM"), &fmt, 240., 112.)?
        };
        assert!(surface.gradient.borrow().is_none());
        let sample = |start| -> Result<[usize; 2]> {
            surface.draw(|s, _, _| {
                s.highlight(
                    &layout,
                    0.,
                    240.,
                    crate::music::Cursor {
                        start,
                        end: start + 1,
                        fraction: 0.5,
                    },
                    1.,
                    (1.0, 0xD1 as f32 / 255.0, 0x66 as f32 / 255.0),
                );
                Ok(())
            })?;
            let mut counts = [0; 2];
            for y in (0..96).step_by(2) {
                for x in (0..200).step_by(2) {
                    let rgb = unsafe { GetPixel(surface.bitmap.dc, x, y) }.0;
                    if rgb & 255 > 70 && (rgb & 255) > ((rgb >> 16) & 255) {
                        counts[(y / 48) as usize] += 1;
                    }
                }
            }
            Ok(counts)
        };
        let first = sample(1)?;
        let next = sample(6)?;
        assert!(first[0] > 0 && first[1] == 0, "{first:?}");
        assert!(next[0] > first[0] && next[1] > 0, "{next:?}");
        Ok(())
    }

    #[test]
    fn fade_preserves_pixels_and_redraw_reuses_cleared_bitmap_and_brush() {
        let factory = factory();
        let cache = SurfaceCache::default();
        let size = (48, 32);
        let mut handles = None;
        cache
            .paint(
                &factory,
                size,
                |s, w, h| {
                    handles = Some((s.bitmap.bitmap, s.ink.clone(), s.shadow.clone()));
                    unsafe {
                        s.FillRectangle(
                            &D2D_RECT_F {
                                left: 0.,
                                top: 0.,
                                right: w,
                                bottom: h,
                            },
                            s.ink(color((1., 0., 0.), 1.)),
                        );
                        s.FillRectangle(
                            &D2D_RECT_F {
                                left: 16.,
                                top: 0.,
                                right: w,
                                bottom: h,
                            },
                            s.ink(color((0., 1., 0.), 1.)),
                        );
                    }
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap();
        let (bitmap, ink, shadow) = handles.unwrap();
        for _ in 0..10 {
            cache
                .fade(size, |s| {
                    assert_eq!(s.bitmap.bitmap, bitmap);
                    unsafe {
                        assert_eq!(GetPixel(s.bitmap.dc, 5, 5).0, 0xff);
                        assert_eq!(GetPixel(s.bitmap.dc, 20, 5).0, 0xff00);
                    }
                    Ok(())
                })
                .unwrap()
                .unwrap();
        }
        cache
            .paint(
                &factory,
                size,
                |_, _, _| Ok(()),
                |s| {
                    assert_eq!(s.bitmap.bitmap, bitmap);
                    assert_eq!(s.ink, ink);
                    assert_eq!(s.shadow, shadow);
                    assert_eq!(unsafe { GetPixel(s.bitmap.dc, 5, 5).0 }, 0);
                    Ok(())
                },
            )
            .unwrap();
        drop((ink, shadow));
        let query = || unsafe {
            let mut info = BITMAP::default();
            GetObjectW(
                bitmap,
                size_of::<BITMAP>() as i32,
                Some(std::ptr::from_mut(&mut info).cast()),
            )
        };
        assert!(query() > 0);
        cache.clear();
        assert_eq!(query(), 0);
        assert!(cache.fade(size, |_| unreachable!()).is_none());
    }

    #[test]
    #[ignore = "process-wide GDI counts require an isolated run"]
    fn surface_gdi_stress() {
        use windows::Win32::System::Threading::{
            GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources,
        };
        let count = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let factory = factory();
        let cache = SurfaceCache::default();
        let paint = |w| {
            cache
                .paint(&factory, (w, 200), |_, _, _| Ok(()), |_| Ok(()))
                .unwrap()
        };
        for w in [800, 801] {
            paint(w);
        }
        cache.clear();
        let before = count();
        for clear in [true, false] {
            let start = std::time::Instant::now();
            for _ in 0..100 {
                if clear {
                    cache.clear();
                }
                paint(800);
            }
            eprintln!("clear={clear} elapsed={:?}", start.elapsed());
        }
        for i in 0..100 {
            paint(800 + i % 2);
        }
        cache.clear();
        let after = count();
        eprintln!("GDI before={before} after={after}");
        assert!(after <= before + 2);
    }

    #[test]
    fn resize_and_errors_discard_stale_frames_and_allow_recovery() {
        let factory = factory();
        let cache = SurfaceCache::default();
        let size = (64, 32);
        let paint = |size| cache.paint(&factory, size, |_, _, _| Ok(()), |_| Ok(()));
        paint(size).unwrap();
        assert!(cache.fade((96, 48), |_| unreachable!()).is_none());
        paint((96, 48)).unwrap();
        paint(size).unwrap();
        assert!(
            cache
                .paint(
                    &factory,
                    size,
                    |_, _, _| Err(anyhow!("draw")),
                    |_| unreachable!()
                )
                .is_err()
        );
        assert!(cache.fade(size, |_| unreachable!()).is_none());
        paint(size).unwrap();
        assert!(
            cache
                .fade(size, |_| Err(anyhow!("present")))
                .unwrap()
                .is_err()
        );
        assert!(cache.fade(size, |_| unreachable!()).is_none());
        paint((1025, 1024)).unwrap();
        assert!(cache.fade((1025, 1024), |_| unreachable!()).is_none());
        paint(size).unwrap();
    }
}
