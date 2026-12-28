//! Rust-only (no C# counterpart): drawing through a colour lookup table.
//!
//! The effect chain is bitmap -> `Border` (clamps at the bitmap edge like `DrawBitmap`) -> (opaque alpha, for `IGNORE`
//! bitmaps only: an effect reads their fourth byte as alpha) -> `LookupTable3D` -> `Opacity` (below 1 only).
//! `LookupTable3D` does not take the layout of [`DisplayLut`]: its x axis is the input blue and its texels are R, G, B, A,
//! so the table is rearranged when the effect is made.

use pr_imaging::display_lut::DisplayLut;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE, D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT, D2D1_COMPOSITE_MODE_SOURCE_OVER,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1Border, CLSID_D2D1ColorMatrix, CLSID_D2D1LookupTable3D, CLSID_D2D1Opacity,
    D2D1_BUFFER_PRECISION_8BPC_UNORM, D2D1_COLORMATRIX_PROP_ALPHA_MODE, D2D1_COLORMATRIX_PROP_COLOR_MATRIX,
    D2D1_INTERPOLATION_MODE, D2D1_LOOKUPTABLE3D_PROP_LUT, D2D1_OPACITY_PROP_OPACITY, D2D1_PROPERTY_TYPE,
    D2D1_PROPERTY_TYPE_ENUM, D2D1_PROPERTY_TYPE_FLOAT, D2D1_PROPERTY_TYPE_IUNKNOWN, D2D1_PROPERTY_TYPE_MATRIX_5X4,
    D2D1_UNIT_MODE_DIPS, D2D1_UNIT_MODE_PIXELS, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1DeviceContext2, ID2D1Effect,
    ID2D1Image,
};
use windows::core::{GUID, Interface};
use windows_numerics::{Matrix3x2, Vector2};

use super::com::{GfxError, ResultExt};

/// Keeps R, G and B and sets alpha to 1 (rows are the inputs R, G, B, A and 1; columns the outputs R, G, B, A).
#[rustfmt::skip]
const OPAQUE_MATRIX: [f32; 20] = [
    1.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0,
    0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 1.0,
];

/// The texels of `lut` as `LookupTable3D` reads them: R, G, B, A, the input blue changing fastest and red slowest.
fn effect_texels(lut: &DisplayLut) -> Vec<u8> {
    let size = lut.size();
    let table = lut.bgra();
    let mut texels = Vec::with_capacity(table.len());
    for r in 0..size {
        for g in 0..size {
            for b in 0..size {
                let at = ((b * size + g) * size + r) * 4;
                texels.extend_from_slice(&[table[at + 2], table[at + 1], table[at], 255]);
            }
        }
    }
    texels
}

fn create_effect(context: &ID2D1DeviceContext, clsid: &GUID) -> Result<ID2D1Effect, GfxError> {
    // SAFETY: `context` is a live owned interface; `clsid` is a constant that outlives the call.
    unsafe { context.CreateEffect(clsid) }.gfx("ID2D1DeviceContext::CreateEffect")
}

fn set_value(effect: &ID2D1Effect, index: i32, kind: D2D1_PROPERTY_TYPE, data: &[u8]) -> Result<(), GfxError> {
    // SAFETY: `effect` is a live owned interface; `data` outlives the call, which copies it, and its length is passed with it.
    unsafe { effect.SetValue(index as u32, kind, data) }.gfx("ID2D1Effect::SetValue")
}

fn set_input(effect: &ID2D1Effect, image: Option<&ID2D1Image>) {
    // SAFETY: `effect` is a live owned interface of one input; it takes its own reference to `image` (or drops the old one).
    unsafe { effect.SetInput(0, image, true) };
}

fn output(effect: &ID2D1Effect) -> Result<ID2D1Image, GfxError> {
    // SAFETY: `effect` is a live owned interface.
    unsafe { effect.GetOutput() }.gfx("ID2D1Effect::GetOutput")
}

/// The effects that draw bitmaps through one table. Made once per table and device; drawing changes inputs only.
#[derive(Debug)]
pub struct TableEffect {
    border: ID2D1Effect,
    table: ID2D1Effect,
    fade: ID2D1Effect,
    border_output: ID2D1Image,
    opaque_output: ID2D1Image,
    table_output: ID2D1Image,
    fade_output: ID2D1Image,
}

impl TableEffect {
    /// Everything that can fail happens here, so [`Self::draw`] has no failure path of its own.
    pub fn new(context: &ID2D1DeviceContext, lut: &DisplayLut) -> Result<Self, GfxError> {
        let size = u32::try_from(lut.size()).unwrap_or(0);
        let texels = effect_texels(lut);
        let context2: ID2D1DeviceContext2 = context.cast().gfx("ID2D1DeviceContext::QueryInterface")?;
        // SAFETY: the extents and strides describe exactly the `size`^3 * 4 bytes of `texels` (a `DisplayLut` is a full cube);
        // all three are borrowed for the call, which copies the data.
        let lookup = unsafe {
            context2.CreateLookupTable3D(
                D2D1_BUFFER_PRECISION_8BPC_UNORM,
                &[size, size, size],
                &texels,
                &[size * 4, size * size * 4],
            )
        }
        .gfx("ID2D1DeviceContext2::CreateLookupTable3D")?;

        let border = create_effect(context, &CLSID_D2D1Border)?;
        let opaque = create_effect(context, &CLSID_D2D1ColorMatrix)?;
        let table = create_effect(context, &CLSID_D2D1LookupTable3D)?;
        let fade = create_effect(context, &CLSID_D2D1Opacity)?;

        let matrix: Vec<u8> = OPAQUE_MATRIX.iter().flat_map(|value| value.to_ne_bytes()).collect();
        set_value(
            &opaque,
            D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0,
            D2D1_PROPERTY_TYPE_MATRIX_5X4,
            &matrix,
        )?;
        // Straight: a premultiplied input would be divided by the fourth byte first.
        set_value(
            &opaque,
            D2D1_COLORMATRIX_PROP_ALPHA_MODE.0,
            D2D1_PROPERTY_TYPE_ENUM,
            &D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT.0.to_ne_bytes(),
        )?;
        // The property takes the interface pointer and holds its own reference.
        set_value(
            &table,
            D2D1_LOOKUPTABLE3D_PROP_LUT.0,
            D2D1_PROPERTY_TYPE_IUNKNOWN,
            &(lookup.as_raw() as usize).to_ne_bytes(),
        )?;

        let border_output = output(&border)?;
        set_input(&opaque, Some(&border_output));
        let opaque_output = output(&opaque)?;
        let table_output = output(&table)?;
        set_input(&fade, Some(&table_output));
        let fade_output = output(&fade)?;
        Ok(Self {
            border,
            table,
            fade,
            border_output,
            opaque_output,
            table_output,
            fade_output,
        })
    }

    /// Draws `source` (bitmap pixels) of `bitmap` through the table, placed by `to_pixels` (bitmap pixels to device pixels).
    /// The table applies to the bitmap pixels, then `mode` scales the result. Call it between `BeginDraw` and `EndDraw`; it
    /// leaves the unit mode at DIPs and the transform at `to_pixels`, which the caller puts back.
    pub fn draw(
        &self,
        context: &ID2D1DeviceContext,
        bitmap: &ID2D1Bitmap1,
        source: &D2D_RECT_F,
        to_pixels: &Matrix3x2,
        opacity: f32,
        mode: D2D1_INTERPOLATION_MODE,
    ) {
        // SAFETY: `bitmap` is a live owned interface; the call takes no pointers.
        let opaque = unsafe { bitmap.GetPixelFormat() }.alphaMode == D2D1_ALPHA_MODE_IGNORE;
        // SAFETY: as above; `ID2D1Bitmap1` is an `ID2D1Image`.
        unsafe { self.border.SetInput(0, bitmap, true) };
        let head = if opaque {
            &self.opaque_output
        } else {
            &self.border_output
        };
        set_input(&self.table, Some(head));
        let mut image = &self.table_output;
        if opacity < 1.0
            && set_value(
                &self.fade,
                D2D1_OPACITY_PROP_OPACITY.0,
                D2D1_PROPERTY_TYPE_FLOAT,
                &opacity.to_ne_bytes(),
            )
            .is_ok()
        {
            image = &self.fade_output;
        }
        let offset = Vector2::new(source.left, source.top);
        // SAFETY: `context` and `image` are live interfaces of one device with a draw open; `to_pixels`, `offset` and
        // `source` outlive the calls.
        // Pixel units: in DIPs, Direct2D would first resample the 96 dpi bitmap to the target's dpi, ahead of the table.
        unsafe {
            context.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
            context.SetTransform(to_pixels);
            context.DrawImage(
                image,
                Some(&offset),
                Some(source),
                mode,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
            context.SetUnitMode(D2D1_UNIT_MODE_DIPS);
        }
        // The effect must not keep the tile alive after the image cache releases it.
        set_input(&self.border, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_texels_are_rgba_with_blue_changing_fastest() {
        // Point (r, g, b) of a 2-cube is number b * 4 + g * 2 + r, and holds three values that name it.
        let points: Vec<[u8; 3]> = (0..8_u8).map(|i| [i * 3, i * 3 + 1, i * 3 + 2]).collect();
        let lut = DisplayLut::from_rgb(2, &points).unwrap();
        #[rustfmt::skip]
        let expected: [u8; 32] = [
            0, 1, 2, 255,
            12, 13, 14, 255,
            6, 7, 8, 255,
            18, 19, 20, 255,
            3, 4, 5, 255,
            15, 16, 17, 255,
            9, 10, 11, 255,
            21, 22, 23, 255,
        ];
        assert_eq!(effect_texels(&lut), expected);
    }
}
