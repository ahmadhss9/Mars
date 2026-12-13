use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ptr::null;
use std::sync::Arc;

use windows::core::{Interface, Result};
use windows::Storage::Streams::{DataReader, IRandomAccessStreamReference};
use windows::Win32::Foundation::{E_FAIL, HGLOBAL};
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;

use crate::gfx::Color;
use super::dominant_color;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Image {
    pub key: u64,
    pub bytes: Arc<[u8]>,
}

impl Image {
    fn new(bytes: Vec<u8>) -> Self {
        let mut hash = DefaultHasher::new();
        bytes.hash(&mut hash);
        Self { key: hash.finish(), bytes: bytes.into() }
    }
}

pub(super) fn read_stream(reference: IRandomAccessStreamReference, limit: u32) -> Option<Vec<u8>> {
    let stream = reference.OpenReadAsync().ok()?.get().ok()?;
    let size = u32::try_from(stream.Size().ok()?).ok()?;
    if size == 0 || size > limit {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    if reader.LoadAsync(size).ok()?.get().ok()? != size {
        return None;
    }
    let mut bytes = vec![0u8; size as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    Some(bytes)
}

struct Com;

impl Com {
    fn init() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()?; }
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub(super) fn artwork(bytes: &[u8]) -> Result<(Image, Option<Color>)> {
    let _com = Com::init()?;
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = wic.CreateDecoderFromStream(&stream, null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let source = frame.cast::<IWICBitmapSource>()?;
        let small = scale(&wic, &source, 192)?;
        let tint = sample_tint(&wic, &small)?;
        Ok((png(&wic, &small)?, tint))
    }
}

pub(super) fn logo(bytes: &[u8]) -> Result<Image> {
    let _com = Com::init()?;
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = wic.CreateDecoderFromStream(&stream, null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?.cast::<IWICBitmapSource>()?;
        png(&wic, &scale(&wic, &frame, 48)?)
    }
}

pub(super) fn shell_icon(bitmap: HBITMAP) -> Result<Image> {
    struct OwnedBitmap(HBITMAP);
    impl Drop for OwnedBitmap {
        fn drop(&mut self) {
            unsafe { let _ = DeleteObject(self.0); }
        }
    }
    let bitmap = OwnedBitmap(bitmap);
    let _com = Com::init()?;
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let icon = wic.CreateBitmapFromHBITMAP(bitmap.0, None, WICBitmapUsePremultipliedAlpha)?.cast::<IWICBitmapSource>()?;
        png(&wic, &scale(&wic, &icon, 48)?)
    }
}

fn scale(wic: &IWICImagingFactory, source: &IWICBitmapSource, limit: u32) -> Result<IWICBitmapSource> {
    let (mut width, mut height) = (0, 0);
    unsafe { source.GetSize(&mut width, &mut height)?; }
    if width == 0 || height == 0 || width.max(height) > 4096 {
        return Err(E_FAIL.into());
    }
    if width.max(height) <= limit {
        return Ok(source.clone());
    }
    let factor = f64::from(limit) / f64::from(width.max(height));
    let size = |value| (f64::from(value) * factor).round().max(1.0) as u32;
    unsafe {
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(source, size(width), size(height), WICBitmapInterpolationModeFant)?;
        scaler.cast()
    }
}

fn sample_tint(wic: &IWICImagingFactory, source: &IWICBitmapSource) -> Result<Option<Color>> {
    let icon = scale(wic, source, 32)?;
    unsafe {
        let (mut width, mut height) = (0, 0);
        icon.GetSize(&mut width, &mut height)?;
        let converter = wic.CreateFormatConverter()?;
        converter.Initialize(&icon, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        converter.CopyPixels(null(), width * 4, &mut pixels)?;
        Ok(dominant_color(&pixels))
    }
}

fn png(wic: &IWICImagingFactory, source: &IWICBitmapSource) -> Result<Image> {
    unsafe {
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or(E_FAIL)?;
        frame.Initialize(None)?;
        let (mut width, mut height) = (0, 0);
        source.GetSize(&mut width, &mut height)?;
        frame.SetSize(width, height)?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut format)?;
        let converter = wic.CreateFormatConverter()?;
        converter.Initialize(source, &format, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        frame.WriteSource(&converter, null())?;
        frame.Commit()?;
        encoder.Commit()?;
        let mut stats = STATSTG::default();
        stream.Stat(&mut stats, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let len = u32::try_from(stats.cbSize).map_err(|_| E_FAIL)?;
        let mut bytes = vec![0u8; len as usize];
        let mut written = 0;
        stream.Read(bytes.as_mut_ptr().cast(), len, Some(&mut written)).ok()?;
        if written != len {
            return Err(E_FAIL.into());
        }
        Ok(Image::new(bytes))
    }
}
