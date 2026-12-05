//! A graphics effect the compositor can run: Direct2D's alpha mask, which keeps a picture only
//! where (and as much as) a mask picture is opaque. The glass uses it to cut its blur to a
//! smooth rounded shape: Windows' own clips draw rounded corners jagged, and its mask brush
//! won't take the blur as its picture, but an effect will.

use std::sync::Mutex;
use windows::Foundation::IPropertyValue;
use windows::Graphics::Effects::{IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl};
use windows::UI::Composition::{CompositionBrush, CompositionEffectBrush, CompositionEffectSourceParameter, Compositor};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::System::WinRT::Graphics::Direct2D::{GRAPHICS_EFFECT_PROPERTY_MAPPING, IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl};
use windows::core::*;

/// Direct2D's alpha mask effect (CLSID_D2D1AlphaMask).
const ALPHA_MASK: GUID = GUID::from_u128(0xc80ecff0_3fd5_4f05_8328_c5d1724b4f0a);

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct AlphaMask {
    name: Mutex<HSTRING>,
    sources: [IGraphicsEffectSource; 2],
}

impl IGraphicsEffect_Impl for AlphaMask_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.lock().map(|n| n.clone()).unwrap_or_default())
    }
    fn SetName(&self, name: &HSTRING) -> Result<()> {
        if let Ok(mut n) = self.name.lock() {
            *n = name.clone();
        }
        Ok(())
    }
}

impl IGraphicsEffectSource_Impl for AlphaMask_Impl {}

impl IGraphicsEffectD2D1Interop_Impl for AlphaMask_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(ALPHA_MASK)
    }
    fn GetNamedPropertyMapping(&self, _name: &PCWSTR, _index: *mut u32, _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING) -> Result<()> {
        Err(E_INVALIDARG.into())
    }
    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(0)
    }
    fn GetProperty(&self, _index: u32) -> Result<IPropertyValue> {
        Err(E_INVALIDARG.into())
    }
    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        self.sources.get(index as usize).cloned().ok_or_else(|| E_INVALIDARG.into())
    }
    fn GetSourceCount(&self) -> Result<u32> {
        Ok(2)
    }
}

/// A brush showing `picture` only where `mask` is opaque, with soft (anti-aliased) edges.
pub fn masked(c: &Compositor, picture: &CompositionBrush, mask: &CompositionBrush) -> Result<CompositionEffectBrush> {
    let source = |name: &str| -> Result<IGraphicsEffectSource> { CompositionEffectSourceParameter::Create(&HSTRING::from(name))?.cast() };
    let effect: IGraphicsEffect = AlphaMask { name: Mutex::new(HSTRING::from("mask")), sources: [source("picture")?, source("mask")?] }.into();
    let brush = c.CreateEffectFactory(&effect)?.CreateBrush()?;
    brush.SetSourceParameter(&HSTRING::from("picture"), picture)?;
    brush.SetSourceParameter(&HSTRING::from("mask"), mask)?;
    Ok(brush)
}
