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

/// Direct2D's saturation effect (CLSID_D2D1Saturation): property 0 is the saturation.
const SATURATION: GUID = GUID::from_u128(0x5cb2d9cf_327d_459f_a0ce_40c0b2086bf7);

/// One Direct2D effect with one source and float properties (by index).
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Simple {
    name: Mutex<HSTRING>,
    id: GUID,
    source: IGraphicsEffectSource,
    props: Vec<f32>,
}

impl IGraphicsEffect_Impl for Simple_Impl {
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

impl IGraphicsEffectSource_Impl for Simple_Impl {}

impl IGraphicsEffectD2D1Interop_Impl for Simple_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(self.id)
    }
    fn GetNamedPropertyMapping(&self, _name: &PCWSTR, _index: *mut u32, _mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING) -> Result<()> {
        Err(E_INVALIDARG.into())
    }
    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(self.props.len() as u32)
    }
    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        let v = *self.props.get(index as usize).ok_or_else(|| Error::from(E_INVALIDARG))?;
        windows::Foundation::PropertyValue::CreateSingle(v)?.cast()
    }
    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        if index == 0 { Ok(self.source.clone()) } else { Err(E_INVALIDARG.into()) }
    }
    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

/// Like `masked`, but the picture's colours are made more vivid first (`saturation` 1 = as is):
/// liquid glass lets what's behind it glow through.
pub fn vivid_masked(c: &Compositor, picture: &CompositionBrush, mask: &CompositionBrush, saturation: f32) -> Result<CompositionEffectBrush> {
    let source = |name: &str| -> Result<IGraphicsEffectSource> { CompositionEffectSourceParameter::Create(&HSTRING::from(name))?.cast() };
    let vivid: IGraphicsEffect = Simple { name: Mutex::new(HSTRING::from("vivid")), id: SATURATION, source: source("picture")?, props: vec![saturation] }.into();
    let effect: IGraphicsEffect = AlphaMask { name: Mutex::new(HSTRING::from("mask")), sources: [vivid.cast()?, source("mask")?] }.into();
    let brush = c.CreateEffectFactory(&effect)?.CreateBrush()?;
    brush.SetSourceParameter(&HSTRING::from("picture"), picture)?;
    brush.SetSourceParameter(&HSTRING::from("mask"), mask)?;
    Ok(brush)
}
