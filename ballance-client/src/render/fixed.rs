//! CK's Gouraud lighting uses the stored colour values, before texture
//! modulation. Convert to linear only at the output of that legacy pipeline.
use super::scene;
use ballance_core::resources::ResourcePack;
use bevy::prelude::*;
use bevy::{
    asset::{AssetPath, embedded_asset, embedded_path, io::embedded::EMBEDDED, uuid_handle},
    mesh::MeshVertexBufferLayoutRef,
    pbr::{MaterialPipeline, MaterialPipelineKey},
    render::render_resource::{
        AsBindGroup, BlendComponent, BlendFactor, BlendOperation, BlendState, CompareFunction,
        Face, RenderPipelineDescriptor, ShaderType, SpecializedMeshPipelineError,
    },
    render::storage::ShaderBuffer,
    shader::ShaderRef,
};
use virtools_runtime::assets::{
    appearance::{Light, rgba},
    table::Cell,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, ShaderType)]
pub struct Lamp {
    pub position: Vec4,
    pub direction: Vec4,
    pub color: Vec4,
    pub attenuation: Vec4,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, ShaderType)]
pub struct Lighting {
    pub ambient: Vec4,
    pub lamps: [Lamp; 8],
    pub counts: UVec4,
}
#[derive(Clone, Copy, Debug, PartialEq, ShaderType)]
pub struct Surface {
    pub diffuse: Vec4,
    pub ambient: Vec4,
    pub specular: Vec4,
    pub emissive: Vec4,
    /// power, lighting (0 lit / 1 vertex diffuse / 2 material diffuse),
    /// alpha reference, texture blend
    pub settings: Vec4,
    pub alpha_test: UVec4,
}
impl Default for Surface {
    fn default() -> Self {
        Self {
            diffuse: Vec4::ONE,
            ambient: Vec4::ZERO,
            specular: Vec4::ZERO,
            emissive: Vec4::ZERO,
            settings: Vec4::new(0., 1., -1., 2.),
            alpha_test: UVec4::ZERO,
        }
    }
}
// Every CK material sees the same scene lights. Keep this binding stable while
// ShaderBuffer updates its existing GPU allocation instead of rebuilding every
// material bind group when a spawn/respawn light fades.
pub const LIGHTING_BUFFER: Handle<ShaderBuffer> =
    uuid_handle!("a3028b52-d289-4ac7-89f8-8ee4dd7139a3");
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone, PartialEq)]
#[bind_group_data(MaterialKey)]
pub struct FixedMaterial {
    #[uniform(0)]
    pub surface: Surface,
    #[texture(1)]
    #[sampler(2)]
    pub texture: Option<Handle<Image>>,
    #[storage(3, read_only)]
    pub lighting: Handle<ShaderBuffer>,
    pub alpha: AlphaMode,
    pub double_sided: bool,
    pub blend: Option<[u8; 2]>,
    pub depth_write: bool,
    pub depth_compare: u8,
    pub texture_cutout: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MaterialKey {
    double_sided: bool,
    blend: Option<[u8; 2]>,
    depth_write: bool,
    depth_compare: u8,
}
impl From<&FixedMaterial> for MaterialKey {
    fn from(m: &FixedMaterial) -> Self {
        Self {
            double_sided: m.double_sided,
            blend: m.blend,
            depth_write: m.depth_write,
            depth_compare: m.depth_compare,
        }
    }
}
impl Default for FixedMaterial {
    fn default() -> Self {
        Self {
            surface: Surface::default(),
            texture: None,
            lighting: LIGHTING_BUFFER,
            alpha: AlphaMode::Opaque,
            double_sided: true,
            blend: None,
            depth_write: true,
            depth_compare: 4,
            texture_cutout: false,
        }
    }
}
impl FixedMaterial {
    pub fn color_key(&mut self, enabled: bool) {
        self.texture_cutout = enabled;
        if enabled {
            self.surface.alpha_test.x = 5;
            self.surface.settings.z = 0.;
            if matches!(self.alpha, AlphaMode::Opaque) {
                self.alpha = AlphaMode::Mask(0.);
            }
        }
    }
    pub fn authored(m: &virtools_runtime::assets::appearance::Material, prelit: bool) -> Self {
        let threshold = (m.flags >> 24) as f32 / 255.;
        Self {
            surface: Surface {
                diffuse: Vec4::from_array(m.diffuse),
                ambient: Vec4::from_array(m.ambient),
                specular: Vec4::from_array(m.specular),
                emissive: Vec4::from_array(m.emissive),
                settings: Vec4::new(m.power, f32::from(prelit), threshold, (m.modes & 15) as f32),
                alpha_test: UVec4::new(
                    if m.flags & 0x10 != 0 {
                        (m.flags >> 16) & 15
                    } else {
                        0
                    },
                    0,
                    0,
                    0,
                ),
            },
            alpha: if m.flags & 8 != 0 {
                AlphaMode::Blend
            } else if m.flags & 0x10 != 0 {
                AlphaMode::Mask(threshold)
            } else {
                AlphaMode::Opaque
            },
            blend: (m.flags & 8 != 0)
                .then_some([((m.modes >> 12) & 15) as u8, ((m.modes >> 16) & 15) as u8]),
            depth_write: m.flags & 2 != 0,
            depth_compare: ((m.flags >> 8) & 15) as u8,
            double_sided: m.flags & 1 != 0,
            ..default()
        }
    }
    pub fn properties(
        &mut self,
        properties: &std::collections::BTreeMap<String, virtools_runtime::assets::parameter::Value>,
    ) {
        DrawState::read(properties).apply(self);
        for (name, color) in [
            ("diffuse", &mut self.surface.diffuse),
            ("ambient", &mut self.surface.ambient),
            ("specular", &mut self.surface.specular),
            ("emissive", &mut self.surface.emissive),
        ] {
            if let Some(value) = properties
                .get(name)
                .and_then(|v| v.float_values().ok())
                .and_then(|v| <[f32; 4]>::try_from(v).ok())
            {
                *color = Vec4::from_array(value);
            }
        }
        self.color_key(self.texture_cutout);
    }
}
impl bevy::pbr::Material for FixedMaterial {
    fn vertex_shader() -> ShaderRef {
        AssetPath::from_path_buf(embedded_path!("fixed.wgsl"))
            .with_source(EMBEDDED)
            .into()
    }
    fn fragment_shader() -> ShaderRef {
        Self::vertex_shader()
    }
    fn alpha_mode(&self) -> AlphaMode {
        self.alpha
    }
    fn specialize(
        _: &MaterialPipeline,
        d: &mut RenderPipelineDescriptor,
        _: &MeshVertexBufferLayoutRef,
        key: MaterialPipelineKey<Self>,
    ) -> std::result::Result<(), SpecializedMeshPipelineError> {
        d.primitive.cull_mode = (!key.bind_group_data.double_sided).then_some(Face::Back);
        if let Some(depth) = &mut d.depth_stencil {
            depth.depth_write_enabled = Some(key.bind_group_data.depth_write);
            // CK compares conventional depth; Bevy uses reverse Z.
            depth.depth_compare = Some(match key.bind_group_data.depth_compare {
                1 => CompareFunction::Never,
                2 => CompareFunction::Greater,
                3 => CompareFunction::Equal,
                4 => CompareFunction::GreaterEqual,
                5 => CompareFunction::Less,
                6 => CompareFunction::NotEqual,
                7 => CompareFunction::LessEqual,
                _ => CompareFunction::Always,
            });
        }
        if let Some(factors) = key.bind_group_data.blend {
            if let Some(target) = d
                .fragment
                .as_mut()
                .and_then(|f| f.targets.first_mut())
                .and_then(Option::as_mut)
            {
                target.blend = Some(blend_state(factors));
            }
        }
        Ok(())
    }
}
fn blend_state([src, dst]: [u8; 2]) -> BlendState {
    BlendState {
        color: BlendComponent {
            src_factor: blend_factor(src),
            dst_factor: blend_factor(dst),
            operation: BlendOperation::Add,
        },
        // CK renders to an opaque backbuffer. Reusing its RGB factors for
        // target alpha makes a fading reward punch holes in the viewport
        // when egui composites the image over its background.
        alpha: BlendComponent::OVER,
    }
}
fn blend_factor(mode: u8) -> BlendFactor {
    match mode {
        1 => BlendFactor::Zero,
        2 => BlendFactor::One,
        3 => BlendFactor::Src,
        4 => BlendFactor::OneMinusSrc,
        5 => BlendFactor::SrcAlpha,
        6 => BlendFactor::OneMinusSrcAlpha,
        7 => BlendFactor::DstAlpha,
        8 => BlendFactor::OneMinusDstAlpha,
        9 => BlendFactor::Dst,
        10 => BlendFactor::OneMinusDst,
        11 => BlendFactor::SrcAlphaSaturated,
        _ => BlendFactor::One,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{asset::AssetPlugin, pbr::Material, tasks::block_on};
    use std::path::Path;
    use virtools_runtime::{
        assets::parameter::{COLOR, Value},
        context::SceneContext,
    };

    #[test]
    fn fixed_material_resolves_the_embedded_shader() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        install(&mut app);

        let ShaderRef::Path(path) = FixedMaterial::vertex_shader() else {
            panic!("expected an embedded asset path");
        };
        let server = app.world().resource::<AssetServer>();
        let source = server.get_source(path.source().clone()).unwrap();
        assert!(block_on(source.reader().read(path.path())).is_ok());
    }

    #[test]
    fn compiled_scenes_keep_authored_lights_in_preview_and_live_view() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let original = ResourcePack::load(&root).unwrap();
        let level = ResourcePack::load_rule_assets(&root, 1).unwrap();
        let menu = ResourcePack::load_menu_assets(&root).unwrap();
        for native in [&level, &menu] {
            for entry in native.entries() {
                let authored = original.resource(&entry.namespace).unwrap();
                for (id, object) in authored.document.objects.iter().enumerate() {
                    if let Some(light) = Light::decode(object).unwrap() {
                        assert!((1..=3).contains(&light.kind));
                        assert!(light.range >= 0. && light.power >= 0.);
                        assert_eq!(entry.scene.light(id as u32).unwrap(), Some(light));
                        assert_eq!(entry.scene.hidden(id as u32), authored.hidden(id as u32));
                        if object.name == b"Light_Ingame" {
                            assert_eq!(light.kind, 3);
                            assert!(light.active && light.specular);
                        }
                    }
                }
            }
        }
        let expected = preview(&original, 1);
        assert!(expected.counts.x > 0);
        assert_eq!(preview(&level, 1), expected);

        let live = |pack: &ResourcePack| {
            let mut scene = SceneContext::default();
            scene.load("Gameplay", pack.resource("Gameplay").unwrap(), None).unwrap();
            let id = scene.find("Gameplay", b"Light_Ingame", 39).unwrap();
            let object = scene.object_mut(id).unwrap();
            object.hidden = false;
            object
                .properties
                .insert("light_color".into(), Value::floats(COLOR, [0.25, 0.5, 0.75, 1.]));
            lighting(pack, 1, Some((&scene, &[id])))
        };
        let expected = live(&original);
        assert_eq!(expected.counts.x, 1);
        assert!(expected.lamps[0].color.x > 0.);
        assert_eq!(live(&level), expected);
    }

    #[test]
    fn fading_life_reward_layers_keep_the_composited_viewport_opaque() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let pack = ResourcePack::load(&root).unwrap();
        let life = pack.resource("P_Extra_Life").unwrap();
        let mut layers = 0;
        for object in life.document.objects.iter().filter(|o| o.class_id == 30) {
            let material = virtools_runtime::assets::appearance::Material::decode(object)
                .unwrap()
                .unwrap();
            let fixed = FixedMaterial::authored(&material, true);
            let Some(factors) = fixed.blend else {
                continue;
            };
            layers += 1;
            let blend = blend_state(factors);
            // Keep the asset's original RGB equation, but preserve the
            // opaque clear alpha through every stage of its fade animation.
            assert_eq!(blend.color.src_factor, blend_factor(factors[0]));
            assert_eq!(blend.color.dst_factor, blend_factor(factors[1]));
            let factor = |factor, alpha: f32| match factor {
                BlendFactor::Zero => 0.,
                BlendFactor::One => 1.,
                BlendFactor::SrcAlpha => alpha,
                BlendFactor::OneMinusSrcAlpha => 1. - alpha,
                _ => panic!("unexpected alpha blend factor"),
            };
            for alpha in [0., 0.1, 0.5, 0.9, 1.] {
                let output = alpha * factor(blend.alpha.src_factor, alpha)
                    + factor(blend.alpha.dst_factor, alpha);
                assert!(
                    (output - 1.).abs() < 1e-6,
                    "{} alpha={alpha}: {output}",
                    String::from_utf8_lossy(&object.name)
                );
            }
        }
        assert_eq!(layers, 3);
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrawState {
    alpha_blend: Option<bool>,
    source: Option<u8>,
    destination: Option<u8>,
    z_write: Option<bool>,
    z_function: Option<u8>,
    texture_blend: Option<u8>,
    alpha_test: Option<bool>,
    alpha_function: Option<u8>,
    alpha_reference: Option<u8>,
}
impl DrawState {
    pub fn read(
        properties: &std::collections::BTreeMap<String, virtools_runtime::assets::parameter::Value>,
    ) -> Self {
        if properties.is_empty() {
            return Self::default();
        }
        let word = |name: &str| properties.get(name).and_then(|v| v.as_word().ok());
        Self {
            alpha_blend: word("alpha_blend").map(|v| v != 0),
            source: word("source_blend").map(|v| v as u8),
            destination: word("destination_blend").map(|v| v as u8),
            z_write: word("z_write").map(|v| v != 0),
            z_function: word("z_function").map(|v| v as u8),
            texture_blend: word("texture_blend").map(|v| v as u8),
            alpha_test: word("alpha_test").map(|v| v != 0),
            alpha_function: word("alpha_function").map(|v| v as u8),
            alpha_reference: word("alpha_reference").map(|v| v as u8),
        }
    }
    pub fn apply(self, m: &mut FixedMaterial) {
        if self.alpha_blend == Some(false) {
            m.alpha = AlphaMode::Opaque;
            m.blend = None;
        }
        if self.alpha_blend == Some(true) || (self.alpha_blend.is_none() && m.blend.is_some()) {
            let old = m.blend.unwrap_or([5, 6]);
            m.alpha = AlphaMode::Blend;
            m.blend = Some([
                self.source.unwrap_or(old[0]),
                self.destination.unwrap_or(old[1]),
            ]);
        }
        if let Some(v) = self.z_write {
            m.depth_write = v;
        }
        if let Some(v) = self.z_function {
            m.depth_compare = v;
        }
        if let Some(v) = self.texture_blend {
            m.surface.settings.w = v as f32;
        }
        if self.alpha_test == Some(false) {
            m.surface.alpha_test.x = 0;
        }
        if self.alpha_test == Some(true) {
            m.surface.alpha_test.x = self.alpha_function.unwrap_or(8) as u32;
        }
        if let Some(v) = self.alpha_reference {
            m.surface.settings.z = v as f32 / 255.;
        }
    }
}
pub fn install(app: &mut App) {
    embedded_asset!(app, "fixed.wgsl");
    app.add_plugins(MaterialPlugin::<FixedMaterial>::default());
}
fn add(lighting: &mut Lighting, light: Light, matrix: [[f32; 4]; 4], color: Option<[f32; 4]>) {
    let slot = lighting.counts.x as usize;
    if slot == lighting.lamps.len() || !light.active {
        return;
    }
    let color = color.unwrap_or(light.color);
    lighting.lamps[slot] = Lamp {
        position: scene::position(matrix[3][..3].try_into().unwrap()).extend(light.range),
        direction: scene::position(matrix[2][..3].try_into().unwrap())
            .normalize_or_zero()
            .extend(light.kind as f32),
        color: Vec4::new(
            color[0] * light.power,
            color[1] * light.power,
            color[2] * light.power,
            f32::from(light.specular),
        ),
        attenuation: Vec4::new(
            light.attenuation[0],
            light.attenuation[1],
            light.attenuation[2],
            0.,
        ),
    };
    lighting.counts.x += 1;
}
pub fn level_cell(pack: &ResourcePack, level: u8, column: &[u8]) -> Option<Cell> {
    let r = pack.resource("Levelinit").ok()?;
    let (_, table) = r
        .tables
        .iter()
        .find(|(id, _)| r.document.objects[**id as usize].name == b"AllLevel")?;
    let column = table.columns.iter().position(|c| c.name == column)?;
    table
        .rows
        .get(level.checked_sub(1)? as usize)?
        .get(column)
        .cloned()
}
fn preview(pack: &ResourcePack, level: u8) -> Lighting {
    let mut out = Lighting::default();
    if let Ok(base) = pack.resource("base") {
        if let Some(settings) = base.lifecycle.settings {
            out.ambient = Vec4::from_array(rgba(settings[1]));
        }
    }
    let color = match level_cell(pack, level, b"Light") {
        Some(Cell::Parameter(Some(id))) => pack
            .resource("Levelinit")
            .ok()
            .and_then(|r| {
                r.parameters
                    .value(id)
                    .ok()
                    .and_then(|v| v.float_values().ok())
            })
            .and_then(|v| v.try_into().ok()),
        _ => None,
    };
    if let Ok(r) = pack.resource("Gameplay") {
        for (&id, entity) in &r.entities {
            if let Ok(Some(light)) = r.light(id)
                && !r.hidden(id)
            {
                add(&mut out, light, entity.world_matrix, color);
            }
        }
    }
    out
}
/// Resolve lighting from the authored level and the currently active CK lights.
pub fn lighting(
    pack: &ResourcePack,
    level: u8,
    live: Option<(&virtools_runtime::context::SceneContext, &[u32])>,
) -> Lighting {
    let mut lighting = preview(pack, level);
    if let Some((scene, lights)) = live {
        lighting.counts.x = 0;
        for &id in lights {
            let Ok(o) = scene.object(id) else {
                continue;
            };
            if o.hidden {
                continue;
            }
            let Some(r) = scene.resources.get(&o.resource) else {
                continue;
            };
            if let (Ok(Some(light)), Some(matrix)) = (r.source.light(o.local), o.matrix) {
                let color = o
                    .properties
                    .get("light_color")
                    .and_then(|v| v.float_values().ok())
                    .and_then(|v| v.try_into().ok());
                add(&mut lighting, light, matrix, color);
            }
        }
    }
    lighting
}

pub fn update_lighting(
    lighting: Lighting,
    buffers: &mut Assets<ShaderBuffer>,
    previous: &mut Option<Lighting>,
) {
    if *previous != Some(lighting) || !buffers.contains(LIGHTING_BUFFER.id()) {
        if let Some(mut buffer) = buffers.get_mut(LIGHTING_BUFFER.id()) {
            // Its size and usage stay constant, so GpuShaderBuffer reuses the
            // existing allocation and all material bindings remain valid.
            buffer.set_data(lighting);
        } else {
            buffers
                .insert(LIGHTING_BUFFER.id(), ShaderBuffer::from(lighting))
                .unwrap();
        }
        *previous = Some(lighting);
    }
}
