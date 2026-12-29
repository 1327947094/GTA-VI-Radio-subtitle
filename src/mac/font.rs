//! System fonts for the subtitle overlay.
use objc2_core_foundation::{
    CFDictionary, CFNumber, CFRetained, CFString, kCFTypeDictionaryKeyCallBacks,
    kCFTypeDictionaryValueCallBacks,
};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontSymbolicTraits, CTFontUIFontType, kCTFontFamilyNameAttribute,
};
use std::ffi::c_void;
use std::ptr;
const FALLBACK_FAMILY: &str = "PingFang SC";
const WGHT_TAG: i32 = 0x7767_6874;
/// CoreText 的粗体 symbolic trait 位（kCTFontTraitBold）。
const TRAIT_BOLD: u32 = 1 << 1;

/// Windows `draw_caption` / `draw_music` 用到的三档字重。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    /// 常规（DWRITE_FONT_WEIGHT_NORMAL = 400）
    Normal,
    /// 半粗（DWRITE_FONT_WEIGHT_SEMI_BOLD = 600）：标签、标题
    SemiBold,
    /// 粗体（DWRITE_FONT_WEIGHT_BOLD = 700）：字幕主行、歌词
    Bold,
}

impl Weight {
    /// `wght` 轴取值（与原 Windows 端 DirectWrite 字重数值一致）。
    pub const fn wght(self) -> f64 {
        match self {
            Weight::Normal => 400.0,
            Weight::SemiBold => 600.0,
            Weight::Bold => 700.0,
        }
    }

    /// 非可变字体的近似：常规不变，半粗/粗体走 Bold symbolic trait。
    fn symbolic(self) -> Option<CTFontSymbolicTraits> {
        match self {
            Weight::Normal => None,
            Weight::SemiBold | Weight::Bold => Some(CTFontSymbolicTraits(TRAIT_BOLD)),
        }
    }
}

fn raw_dictionary(
    keys: &[*const c_void],
    values: &[*const c_void],
) -> Option<CFRetained<CFDictionary>> {
    debug_assert_eq!(keys.len(), values.len());
    let mut key_ptrs: Vec<*const c_void> = keys.to_vec();
    let mut value_ptrs: Vec<*const c_void> = values.to_vec();
    unsafe {
        CFDictionary::new(
            None,
            key_ptrs.as_mut_ptr(),
            value_ptrs.as_mut_ptr(),
            keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    }
}

fn cf_ptr<T: objc2_core_foundation::Type>(value: &CFRetained<T>) -> *const c_void {
    CFRetained::as_ptr(value).as_ptr() as *const c_void
}

fn family_descriptor(family: &str) -> Option<CFRetained<CTFontDescriptor>> {
    let name = CFString::from_str(family);
    let key = unsafe { kCTFontFamilyNameAttribute } as *const CFString as *const c_void;
    let dict = raw_dictionary(&[key], &[cf_ptr(&name)])?;
    Some(unsafe { CTFontDescriptor::with_attributes(&dict) })
}

fn is_variable(descriptor: &CTFontDescriptor) -> bool {
    let probe = unsafe { CTFont::with_font_descriptor(descriptor, 24.0, ptr::null()) };
    match unsafe { probe.variation_axes() } {
        Some(axes) => axes.count() > 0,
        None => false,
    }
}

#[derive(Clone)]
pub struct FontBook {
    family: String,
    variable: bool,
    /// 基础描述符（未指定字号/字重）。系统回退时是 `PingFang SC` 或系统 UI 字体。
    descriptors: [CFRetained<CTFontDescriptor>; 3],
}

impl std::fmt::Debug for FontBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontBook")
            .field("family", &self.family)
            .field("variable", &self.variable)
            .finish()
    }
}

impl FontBook {
    pub fn system() -> Self {
        // 优先 PingFang SC（macOS 的简体中文字体）；描述符无效时退回系统 UI 字体。
        let candidates = family_descriptor(FALLBACK_FAMILY).and_then(|desc| {
            let font = unsafe { CTFont::with_font_descriptor(&desc, 24.0, ptr::null()) };
            let family = unsafe { font.family_name() }.to_string();
            (family == FALLBACK_FAMILY).then_some((family, desc))
        });
        let (family, base) = match candidates {
            Some(pair) => pair,
            None => {
                let font = unsafe {
                    CTFont::new_ui_font_for_language(CTFontUIFontType::System, 24.0, None)
                }
                .unwrap_or_else(|| unsafe {
                    CTFont::with_name(&CFString::from_str("Helvetica"), 24.0, ptr::null())
                });
                let family = unsafe { font.family_name() }.to_string();
                (family, unsafe { font.font_descriptor() })
            }
        };
        let variable = is_variable(&base);
        let descriptors = [Weight::Normal, Weight::SemiBold, Weight::Bold].map(|weight| {
            if variable {
                let axis = CFNumber::new_i32(WGHT_TAG);
                unsafe { base.copy_with_variation(&axis, weight.wght()) }
            } else {
                weight
                    .symbolic()
                    .and_then(|bold| unsafe { base.copy_with_symbolic_traits(bold, bold) })
                    .unwrap_or_else(|| base.clone())
            }
        });
        Self {
            family,
            variable,
            descriptors,
        }
    }

    pub fn description(&self) -> String {
        format!("{}（系统字体）", self.family)
    }

    /// 按逻辑字号（points）与字重创建 `CTFont`。
    pub fn font(&self, size: f32, weight: Weight) -> CFRetained<CTFont> {
        let index = match weight {
            Weight::Normal => 0,
            Weight::SemiBold => 1,
            Weight::Bold => 2,
        };
        let size = if size.is_finite() {
            size.max(1.0)
        } else {
            12.0
        } as f64;
        unsafe { CTFont::with_font_descriptor(&self.descriptors[index], size, ptr::null()) }
    }
}
