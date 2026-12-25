//! Derive a filterable finish from the original diffuse texture. Classify
//! before filtering so a distant steel strap fades into the wood by coverage.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Finish {
    Wood,
    FittedWood,
    Stone,
    Paving,
    Checkpoint,
    Fibre,
    Steel,
    Polished,
    Matte,
}

impl Finish {
    fn classify(filename: &[u8], metal: u32) -> Self {
        let name = String::from_utf8_lossy(filename).to_ascii_lowercase();
        let has = |s: &str| name.contains(s);
        if metal & METAL_MASK_ACHROMATIC != 0
            || has("wood_nailed")
            || has("wood_panel")
            || has("wood_misc")
            || has("modul11_wood")
            || has("modul11_13_wood")
            || has("modul30_d_seiten")
            || has("modul03_floor")
        {
            Self::FittedWood
        } else if has("wood") || has("holz") {
            Self::Wood
        } else if has("paper") || has("sandsack") || has("fabric") {
            Self::Fibre
        } else if has("stone") || has("brick") || has("column") {
            Self::Stone
        } else if has("checkpoint") {
            Self::Checkpoint
        } else if has("floor") || has("modul15") || has("modul16") {
            Self::Paving
        } else if metal & 0xff >= 90 {
            Self::Polished
        } else if metal & 0xff >= 60 || has("modul18") {
            Self::Steel
        } else {
            Self::Matte
        }
    }

    // Work in the painted colour space. The same grey can be paper, mortar or
    // iron. Only allow a conductor where the material actually contains one.
    fn parameters(self, rgb: Vec3, relief: f32) -> (f32, f32, f32) {
        let peak = rgb.max_element();
        let saturation = (peak - rgb.min_element()) / peak.max(0.001);
        let exposed = smooth(0.045, 0.21, peak);
        let neutral = 1. - smooth(0.08, 0.22, saturation);
        let polish = (peak - 0.5) * 0.32 + relief.clamp(-0.2, 0.2);
        // Perceptual roughness, exposed metal fraction, and relief scale.
        let (rough, metal, scale) = match self {
            Self::Fibre => (0.90 - 0.25 * polish, 0., 0.08),
            Self::Stone => (0.82 - 0.85 * polish, 0., 0.94),
            Self::Paving => (0.74 - polish, 0., 0.80),
            Self::Wood => (0.55 - polish, 0., 0.76),
            Self::FittedWood => {
                let iron = neutral * exposed;
                // Weathered fasteners retain a broader lobe than a chrome rail.
                let rough = 0.55 - 0.10 * iron - polish * (1. - 0.55 * iron);
                (rough, 0.84 * iron, 0.73)
            }
            Self::Checkpoint => {
                // The grille is dark cast iron. Keep the recessed holes and
                // surrounding warm stone out of the reflective mask.
                let iron = neutral * smooth(0.13, 0.38, peak);
                (0.74 - 0.15 * iron - 0.48 * polish, 0.60 * iron, 0.52)
            }
            Self::Steel => {
                // Cool grey steel can be blue. Rust, paint and deep seams
                // expose progressively less metal and scatter highlights.
                let rust = smooth(0.045, 0.22, rgb.x - rgb.z);
                let paint = smooth(0.24, 0.53, saturation);
                let clean = (1. - rust.max(paint)) * exposed;
                (0.79 - 0.41 * clean - 0.8 * polish, 0.91 * clean, 0.44)
            }
            // Environment maps contain painted reflections, not ridges.
            Self::Polished => (0.27 - 0.35 * polish, 0.92, 0.),
            Self::Matte => (0.75 - 0.6 * polish, 0., 0.30),
        };
        (rough.clamp(0.24, 0.97), metal, scale)
    }
}

fn smooth(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

// Use a signed offset of exactly 128 for a flat surface. A slope of 0.25
// already tilts a highlight by 14 degrees, so cap the darkest painted edges.
const SLOPE_SCALE: f32 = 508.;
fn pack(slope: Vec2, rough: f32, metal: f32) -> [u8; 4] {
    let xy = slope * SLOPE_SCALE + Vec2::splat(128.);
    [
        xy.x.round() as u8,
        xy.y.round() as u8,
        (rough * 255.).round() as u8,
        (metal * 255.).round() as u8,
    ]
}

fn bake(source: &Image, finish: Finish) -> Option<Image> {
    let size = source.texture_descriptor.size;
    let (w, h) = (size.width as usize, size.height as usize);
    let pixels = source
        .data
        .as_deref()?
        .get(..w.checked_mul(h)?.checked_mul(4)?)?;
    let repeat = matches!(&source.sampler, ImageSampler::Descriptor(s) if s.address_mode_u == ImageAddressMode::Repeat);
    let neighbors = |i: usize, n: usize| {
        let prev = if i > 0 {
            i - 1
        } else if repeat {
            n - 1
        } else {
            0
        };
        let next = if i + 1 < n {
            i + 1
        } else if repeat {
            0
        } else {
            i
        };
        (prev, next)
    };
    let luma = |x: usize, y: usize| {
        let p = &pixels[(y * w + x) * 4..];
        (p[0] as f32 * 0.2126 + p[1] as f32 * 0.7152 + p[2] as f32 * 0.0722) / 255.
    };
    let mut base = Vec::with_capacity(pixels.len());
    for y in 0..h {
        let (t, b) = neighbors(y, h);
        for x in 0..w {
            let (l, r) = neighbors(x, w);
            let (left, right, top, bottom) = (luma(l, y), luma(r, y), luma(x, t), luma(x, b));
            let relief = luma(x, y) - 0.25 * (left + right + top + bottom);
            let p = &pixels[(y * w + x) * 4..];
            let rgb = Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32) / 255.;
            let (rough, metal, scale) = finish.parameters(rgb, relief);
            let slope = Vec2::new(left - right, top - bottom) * (0.5 * scale);
            base.extend_from_slice(&pack(slope, rough, metal));
        }
    }
    // Accumulate the second moment. Subpixel ridges broaden the highlight
    // even when opposing slopes have averaged back to a flat normal.
    let (levels, data) = mip_chain(
        [size.width, size.height],
        base,
        |p, area| {
            let slope = (Vec2::new(p[0] as f32, p[1] as f32) - Vec2::splat(128.)) / SLOPE_SCALE;
            let r = p[2] as f32 / 255.;
            Vec4::new(
                slope.x,
                slope.y,
                r * r + slope.length_squared(),
                p[3] as f32 / 255.,
            ) * area
        },
        |sum, area| {
            let mean = sum / area;
            let slope = mean.xy();
            pack(
                slope,
                (mean.z - slope.length_squared()).max(0.).sqrt(),
                mean.w,
            )
        },
    );
    let mut image = Image::new_uninit(
        size,
        TextureDimension::D2,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = levels;
    image.data = Some(data);
    Some(image)
}

#[derive(Default)]
pub(super) struct Maps {
    handles: HashMap<(AssetId<Image>, Finish), Handle<Image>>,
    pending: Vec<(AssetId<Image>, Finish, AssetId<Image>)>,
}

impl Maps {
    pub(super) fn carry_from(&mut self, previous: &mut Self) {
        self.handles.extend(previous.handles.drain());
        self.pending.append(&mut previous.pending);
    }

    pub(super) fn attach(
        &mut self,
        material: &mut FixedMaterial,
        name: &[u8],
        address: ImageAddressMode,
        images: &Assets<Image>,
    ) {
        let Some(texture) = material.texture.as_ref() else {
            return;
        };
        let flags = material.surface.alpha_test.z;
        if material.surface.settings.y != 0.
            || material.surface.alpha_test.x != 0
            || material.blend.is_some()
            || flags & MATERIAL_LANTERN_GLASS != 0
        {
            return;
        }
        let finish = Finish::classify(name, flags);
        if matches!(
            finish,
            Finish::FittedWood | Finish::Checkpoint | Finish::Steel
        ) {
            material.surface.alpha_test.z |= super::MATERIAL_METAL_INLAYS;
        }
        if address == ImageAddressMode::MirrorRepeat {
            material.surface.alpha_test.z |= super::MATERIAL_MIRRORED;
        }
        let source = texture.id();
        let handle = self.handles.entry((source, finish)).or_insert_with(|| {
            let handle = images.reserve_handle();
            self.pending.push((source, finish, handle.id()));
            handle
        });
        material.detail_map = Some(handle.clone());
    }
}

impl SceneView {
    /// Resolve reserved handles once, on first use. Material handles, static
    /// batches and the acceleration structure survive settings changes.
    pub(crate) fn prepare_material_detail(&mut self, images: &mut Assets<Image>) {
        for (source, finish, dest) in self.detail_maps.pending.drain(..) {
            if let Some(map) = images.get(source).and_then(|image| bake(image, finish)) {
                images.insert(dest, map).expect("reserved detail map");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metal_requires_both_a_suitable_material_and_an_exposed_texel() {
        let grey = Vec3::splat(0.52);
        for finish in [Finish::Fibre, Finish::Stone, Finish::Wood, Finish::Paving] {
            assert_eq!(finish.parameters(grey, 0.).1, 0.);
        }
        let wood = Finish::FittedWood.parameters(Vec3::new(0.65, 0.41, 0.24), 0.);
        let rivet = Finish::FittedWood.parameters(grey, 0.);
        assert_eq!(wood.1, 0.);
        assert!(rivet.1 > 0.8 && rivet.0 < wood.0);
        let rust = Finish::Steel.parameters(Vec3::new(0.60, 0.32, 0.16), 0.);
        let steel = Finish::Steel.parameters(Vec3::new(0.47, 0.50, 0.58), 0.);
        assert!(rust.1 < 0.1 && steel.1 > 0.8 && rust.0 > steel.0);
        let grille = Finish::Checkpoint.parameters(grey, 0.);
        assert!(grille.1 > 0. && grille.0 > rivet.0);
        assert_eq!(Finish::Checkpoint.parameters(Vec3::splat(0.1), 0.).1, 0.);
        assert!(Finish::Wood.parameters(grey, -0.08).0 > Finish::Wood.parameters(grey, 0.08).0);
    }

    #[test]
    fn detail_mips_filter_steel_coverage_and_keep_matte_texels() {
        let image = rgba_image(
            [2, 1],
            vec![128, 128, 128, 255, 160, 96, 42, 255],
            ImageAddressMode::Repeat,
        );
        let map = bake(&image, Finish::FittedWood).unwrap();
        assert_eq!(map.texture_descriptor.format, TextureFormat::Rgba8Unorm);
        assert_eq!(map.texture_descriptor.mip_level_count, 2);
        let pixels = map.data.unwrap();
        assert!(pixels[3] > 200 && pixels[7] == 0);
        assert_eq!(&pixels[8..10], &[128, 128]);
        assert!(pixels[10] > pixels[2] && pixels[10] < pixels[6]);
        assert!(pixels[11].abs_diff(pixels[3] / 2) <= 1);
    }

    #[test]
    fn maps_are_lazy_shared_and_survive_level_changes() {
        let mut images = Assets::<Image>::default();
        let address = ImageAddressMode::Repeat;
        let mut material = FixedMaterial {
            texture: Some(images.add(rgba_image([1, 1], vec![128; 4], address))),
            ..default()
        };
        material.surface.settings.y = 0.;
        let mut view = SceneView::default();
        let name = b"Wood_Nailed.bmp";
        view.detail_maps
            .attach(&mut material, name, address, &images);
        let id = material.detail_map.as_ref().unwrap().id();
        assert!(!images.contains(id));
        let mut next = SceneView::default();
        next.carry_caches_from(&mut view);
        next.detail_maps
            .attach(&mut material, name, address, &images);
        assert_eq!(material.detail_map.as_ref().unwrap().id(), id);
        assert_eq!(next.detail_maps.pending.len(), 1);
        next.prepare_material_detail(&mut images);
        assert!(images.contains(id));
        assert!(next.detail_maps.pending.is_empty());
    }
}
