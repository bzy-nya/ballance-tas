//! Observable presentation state; drawing belongs to the application.
//! Contracts follow CKBuildingBlocks at the commit in third-party/README.md.
use crate::behavior::Dispatch;
use crate::{
    Error, Result,
    assets::parameter::Value,
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
};
use ballance_runtime::effect::Effect;
pub(super) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<Option<BlockResult>> {
    let guid = c.behavior.prototype.unwrap();
    let version = c.behavior.version.unwrap_or(0);
    match c.dispatch() {
        Dispatch::Native(Effect::FlushTextures | Effect::PreloadTextures)
        | Dispatch::Legacy([0x734f73b4, 0x01fc79ac] | [0x416b4f0e, 0x192d339a], 0x10000) => {
            // The virtual render manager records residency without drawing.
            // Both original operations complete in the current behavior pass.
            let upload = guid[0] == 0x416b4f0e;
            let mut scene = r.scene.borrow_mut();
            let textures: Vec<_> = scene
                .objects()
                .filter(|o| o.class == 31)
                .map(|o| o.id)
                .collect();
            let mut count = 0;
            for texture in textures {
                let properties = &mut scene.object_mut(texture)?.properties;
                let resident = properties
                    .get("texture_resident")
                    .map(|v| v.boolean())
                    .transpose()?
                    .unwrap_or(false);
                count += i32::from(upload && !resident);
                properties.insert("texture_resident".into(), Value::truth(upload));
            }
            if upload {
                c.set_output(0, Value::integer(count))?;
            }
        }
        Dispatch::Native(Effect::ReflectionMapping)
        | Dispatch::Legacy([0x7e212b2f, 0x24db67c6], 0x10000) => {
            if c.input_active(1)? {
                c.consume_input(1)?;
                c.activate_output(1)?;
                return Ok(Some(BlockResult::Done));
            }
            if c.input_active(0)? {
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let Some(camera) = c.input_value(1)?.object_id()? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Parameter,
                    retry: false,
                }));
            };
            let mut scene = r.scene.borrow_mut();
            let camera = crate::context::point(
                crate::context::inverse(scene.matrix(target)?)?,
                scene.matrix(camera)?[3][..3].try_into().unwrap(),
            );
            let Some(mesh) = scene.object(target)?.current_mesh else {
                return Ok(Some(BlockResult::Done));
            };
            if !scene.generated_meshes.contains_key(&mesh) {
                let (data, map) = scene.mesh(mesh)?;
                let data = (data.clone(), map.to_vec());
                scene.generated_meshes.insert(mesh, data);
            }
            let mesh = &mut scene.generated_meshes.get_mut(&mesh).unwrap().0;
            mesh.uvs.resize(mesh.positions.len(), [0.0; 2]);
            for ((vertex, normal), uv) in
                mesh.positions.iter().zip(&mesh.normals).zip(&mut mesh.uvs)
            {
                let mut e = std::array::from_fn::<_, 3, _>(|i| camera[i] - vertex[i]);
                let length = e.iter().map(|v| v * v).sum::<f32>().sqrt();
                if length > 0.0 {
                    e.iter_mut().for_each(|v| *v /= length);
                }
                let dot = normal.iter().zip(e).map(|(a, b)| a * b).sum::<f32>();
                let mut reflection =
                    std::array::from_fn::<_, 3, _>(|i| 2.0 * dot * normal[i] - e[i]);
                let length = reflection.iter().map(|v| v * v).sum::<f32>().sqrt();
                if length > 0.0 {
                    reflection.iter_mut().for_each(|v| *v /= length);
                }
                *uv = [(reflection[0] + 1.0) * 0.5, (reflection[2] + 1.0) * 0.5];
            }
            return Ok(Some(BlockResult::ActivateNextFrame));
        }
        Dispatch::Native(Effect::SetBlendModes)
        | Dispatch::Legacy([0x2f572a66, 0x6a9a0088], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            for (slot, name) in [
                "alpha_blend",
                "source_blend",
                "destination_blend",
                "texture_blend",
            ]
            .iter()
            .enumerate()
            {
                if let Some(value) = c.optional_input_value(slot)? {
                    r.scene
                        .borrow_mut()
                        .object_mut(target)?
                        .properties
                        .insert((*name).into(), value);
                }
            }
        }
        Dispatch::Native(Effect::SetAlphaTest)
        | Dispatch::Legacy([0x1cb5661e, 0x5b5d3fda], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            for (slot, name) in ["alpha_test", "alpha_function", "alpha_reference"]
                .iter()
                .enumerate()
            {
                if let Some(value) = c.optional_input_value(slot)? {
                    r.scene
                        .borrow_mut()
                        .object_mut(target)?
                        .properties
                        .insert((*name).into(), value);
                }
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetMaterialBuffer)
        | Dispatch::Legacy([0x1144022f, 0x68fd055c], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let write = c
                .optional_input_value(0)?
                .unwrap_or_else(|| Value::truth(true));
            let function = c
                .optional_input_value(1)?
                .unwrap_or_else(|| Value::integer(4));
            let mut scene = r.scene.borrow_mut();
            let properties = &mut scene.object_mut(target)?.properties;
            properties.insert("z_write".into(), write);
            properties.insert("z_function".into(), function);
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetPrelitColor)
        | Dispatch::Legacy([0x60415d44, 0x0d0174ea], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let quantize = |value: Value| -> Result<Value> {
                Ok(Value::floats(
                    crate::assets::parameter::COLOR,
                    value
                        .float_values()?
                        .into_iter()
                        .map(|v| ((v * 255.0) as i32 as u32 & 255) as f32 * (1.0 / 255.0)),
                ))
            };
            let diffuse = quantize(c.optional_input_value(0)?.unwrap_or_else(|| {
                Value::floats(crate::assets::parameter::COLOR, [1.0, 1.0, 1.0, 0.5])
            }))?;
            let specular = quantize(
                c.optional_input_value(1)?
                    .unwrap_or_else(|| Value::floats(crate::assets::parameter::COLOR, [0.0; 4])),
            )?;
            let mut scene = r.scene.borrow_mut();
            let Some(mesh) = scene.object(target)?.current_mesh else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            if !scene.generated_meshes.contains_key(&mesh) {
                let (data, map) = scene.mesh(mesh)?;
                let data = (data.clone(), map.to_vec());
                scene.generated_meshes.insert(mesh, data);
            }
            let colors: [f32; 4] = diffuse
                .float_values()?
                .try_into()
                .map_err(|_| Error("invalid prelit color".into()))?;
            let data = &mut scene.generated_meshes.get_mut(&mesh).unwrap().0;
            data.flags |= 0x80;
            data.colors.resize(data.positions.len(), colors);
            data.colors.fill(colors);
            scene
                .object_mut(mesh)?
                .properties
                .insert("vertex_specular".into(), specular);
            c.consume_input(0)?;
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::TextureScroller)
        | Dispatch::Legacy([0xf11d010a, 0xfb1d010a], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let scroll = c.input_value(0)?.float_values()?;
            if scroll.len() != 2 {
                return Err(Error("invalid texture scroll vector".into()));
            }
            let channel = c
                .optional_input_value(1)?
                .map(|v| v.as_int())
                .transpose()?
                .unwrap_or(-1);
            if channel != -1 {
                return Err(Error(
                    "additional mesh UV channels are not implemented".into(),
                ));
            }
            let mut scene = r.scene.borrow_mut();
            if !scene.generated_meshes.contains_key(&target) {
                let (data, map) = scene.mesh(target)?;
                let data = (data.clone(), map.to_vec());
                scene.generated_meshes.insert(target, data);
            }
            let mesh = &mut scene.generated_meshes.get_mut(&target).unwrap().0;
            if let Some(first) = mesh.uvs.first() {
                let delta = [
                    scroll[0] - (first[0] as i32) as f32,
                    scroll[1] - (first[1] as i32) as f32,
                ];
                for uv in &mut mesh.uvs {
                    uv[0] += delta[0];
                    uv[1] += delta[1];
                }
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SimpleShadow)
        | Dispatch::Legacy([0x7f0517c2, 0x52cc76bb], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let state_key = format!("simple_shadow:{}", r.global(c.node)?);
            if c.input_active(1)? || c.input_active(0)? {
                let mut scene = r.scene.borrow_mut();
                if let Some(value) = scene.environment.remove(&state_key)
                    && let Some(material) = value.object_id()?
                {
                    scene.delete(&[material].into());
                }
                scene.render_bindings.remove(&(r.resource.into(), c.node));
            }
            if c.input_active(1)? {
                c.consume_input(1)?;
                c.activate_output(1)?;
                return Ok(Some(BlockResult::Done));
            }
            if c.input_active(0)? {
                c.consume_input(0)?;
                c.activate_output(0)?;
                let mut scene = r.scene.borrow_mut();
                let behavior = scene.resolve(r.resource, c.node)?;
                let dynamic = scene.object(behavior)?.dynamic;
                let material = scene.create(
                    30,
                    b"TT_SimpleShadow Material".to_vec(),
                    r.resource,
                    dynamic,
                )?;
                let properties = &mut scene.object_mut(material)?.properties;
                for (name, color) in [
                    ("diffuse", [1.0; 4]),
                    ("emissive", [1.0; 4]),
                    ("specular", [0.0; 4]),
                    ("ambient", [0.0; 4]),
                ] {
                    properties.insert(
                        name.into(),
                        Value::floats(crate::assets::parameter::COLOR, color),
                    );
                }
                properties.insert("texture_address".into(), Value::integer(3));
                properties.insert("texture_blend".into(), Value::integer(2));
                scene.environment.insert(
                    state_key,
                    Value::object([0x55ab12cd, 0x22ae6a8b], Some(material)),
                );
            }
            let map = |ids: &[u32]| {
                ids.iter()
                    .map(|&id| r.global(id))
                    .collect::<Result<Vec<_>>>()
            };
            let binding = crate::context::RenderBinding {
                target,
                inputs: map(&c.behavior.input_parameters)?,
                outputs: map(&c.behavior.output_parameters)?,
                locals: map(&c.behavior.local_parameters)?,
                immediate: true,
            };
            r.scene
                .borrow_mut()
                .render_bindings
                .insert((r.resource.into(), c.node), binding);
            return Ok(Some(BlockResult::ActivateNextFrame));
        }
        Dispatch::Native(Effect::PlanarFilter)
        | Dispatch::Legacy([0x00cd320b, 0x32ed010b], 0x10000) => {
            if c.input_active(1)? {
                c.consume_input(1)?;
                c.activate_output(1)?;
                r.scene
                    .borrow_mut()
                    .render_bindings
                    .remove(&(r.resource.into(), c.node));
                return Ok(Some(BlockResult::Done));
            }
            if c.input_active(0)? {
                c.consume_input(0)?;
                c.activate_output(0)?;
                let map = |ids: &[u32]| {
                    ids.iter()
                        .map(|&id| r.global(id))
                        .collect::<Result<Vec<_>>>()
                };
                let binding = crate::context::RenderBinding {
                    target: r.owner(c.node)?,
                    inputs: map(&c.behavior.input_parameters)?,
                    outputs: map(&c.behavior.output_parameters)?,
                    locals: map(&c.behavior.local_parameters)?,
                    immediate: false,
                };
                r.scene
                    .borrow_mut()
                    .render_bindings
                    .insert((r.resource.into(), c.node), binding);
            }
            return Ok(Some(BlockResult::ActivateNextFrame));
        }
        Dispatch::Native(Effect::ConvertPixelHomogen)
        | Dispatch::Legacy([0x18f96977, 0x18e20f83], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let position = c.input_value(0)?.float_values()?;
            if position.len() != 2 {
                return Err(Error("invalid screen position".into()));
            }
            let divide = c.local_value(0)?.boolean()?;
            let size = {
                let scene = r.scene.borrow();
                let mode = usize::try_from(scene.system.current_driver)
                    .ok()
                    .and_then(|i| scene.system.drivers.get(i))
                    .and_then(|d| {
                        usize::try_from(scene.system.current_mode)
                            .ok()
                            .and_then(|i| d.modes.get(i))
                    })
                    .ok_or_else(|| Error("missing current screen mode".into()))?;
                [mode.width as f32, mode.height as f32]
            };
            let position = std::array::from_fn::<_, 2, _>(|i| {
                if divide {
                    position[i] / size[i]
                } else {
                    position[i] * size[i]
                }
            });
            for (slot, value) in [
                Value::real(crate::assets::parameter::FLOAT, position[0]),
                Value::real(crate::assets::parameter::FLOAT, position[1]),
                Value::floats(crate::assets::parameter::VECTOR2, position),
            ]
            .into_iter()
            .enumerate()
            {
                if slot < c.behavior.output_parameters.len() {
                    c.set_output(
                        slot,
                        crate::value::convert(&value, c.output_value(slot)?.guid)?,
                    )?;
                }
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::TextureSine)
        | Dispatch::Legacy([0x009c1208, 0x3a8d779e], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let scalar = |slot, default| -> Result<f32> {
                Ok(c.optional_input_value(slot)?
                    .map(|v| v.as_word().map(f32::from_bits))
                    .transpose()?
                    .unwrap_or(default))
            };
            let (xamp, yamp, velocity) = (scalar(0, 0.1)?, scalar(1, 0.1)?, scalar(2, 1.0)?);
            let channel = c
                .optional_input_value(3)?
                .map(|v| v.as_int())
                .transpose()?
                .unwrap_or(-1);
            if channel != -1 {
                c.consume_input(0)?;
                c.activate_output(0)?;
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Parameter,
                    retry: false,
                }));
            }
            let saved = c.local_value(0)?.float_values()?;
            let mut time = c.local_value(1)?.float()?;
            let mut scene = r.scene.borrow_mut();
            if !scene.generated_meshes.contains_key(&target) {
                let (data, map) = scene.mesh(target)?;
                let data = (data.clone(), map.to_vec());
                scene.generated_meshes.insert(target, data);
            }
            let mesh = &mut scene.generated_meshes.get_mut(&target).unwrap().0;
            let count = mesh.uvs.len();
            if count == 0 || saved.len() < count * 2 {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Parameter,
                    retry: false,
                }));
            }
            for (i, uv) in mesh.uvs.iter_mut().enumerate() {
                let phase = (i as f32 / count as f32 - 0.5) * 4.0 + time * velocity;
                *uv = [
                    saved[i * 2] + (0.5 - saved[i * 2]) * xamp * phase.cos(),
                    saved[i * 2 + 1] + (0.5 - saved[i * 2 + 1]) * yamp * phase.sin(),
                ];
            }
            time += c.input.delta_millis() * 0.001;
            if velocity != 0.0 && f64::from((time * velocity).abs()) > std::f64::consts::TAU {
                time = (f64::from(time) - std::f64::consts::TAU / f64::from(velocity)) as f32;
            }
            c.set_local(1, Value::real(c.local_value(1)?.guid, time))?;
            c.consume_input(0)?;
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetAsActiveCamera)
        | Dispatch::Legacy([0x368f0ab1, 0x2d8957e4], 0x10000) => {
            let target = r
                .target(c)?
                .ok_or_else(|| Error("null active camera".into()))?;
            r.scene.borrow_mut().environment.insert(
                "active_camera".into(),
                Value::object(crate::assets::parameter::ENTITY_3D, Some(target)),
            );
        }
        Dispatch::Native(Effect::SetClippingPlanes)
        | Dispatch::Legacy([0x652316a2, 0x01aa09a9], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let near = c
                .optional_input_value(0)?
                .map_or(Ok(0.1), |value| value.float())?;
            let far = c
                .optional_input_value(1)?
                .map_or(Ok(200.), |value| value.float())?;
            let mut scene = r.scene.borrow_mut();
            let camera = scene.object_mut(target)?;
            camera.properties.insert(
                "camera_near".into(),
                Value::real(crate::assets::parameter::FLOAT, near),
            );
            camera.properties.insert(
                "camera_far".into(),
                Value::real(crate::assets::parameter::FLOAT, far),
            );
        }
        Dispatch::Native(Effect::Sky) | Dispatch::Legacy([0x36691920, 0x3b261630], 0x10000) => {
            return super::sky::execute(c, r).map(Some);
        }
        Dispatch::Native(Effect::SetLightColor)
        | Dispatch::Legacy([0x32115590, 0x78951230], 0x10000) => {
            let target = r
                .target(c)?
                .ok_or_else(|| Error("null color light".into()))?;
            let color = c.input_value(0)?;
            r.scene
                .borrow_mut()
                .object_mut(target)?
                .properties
                .insert("light_color".into(), color);
        }
        Dispatch::Native(Effect::ChangeTextureVideoFormat)
        | Dispatch::Legacy([0xf56d92ef, 0x41eb20c1], 0x10000) => {
            let target = r
                .target(c)?
                .ok_or_else(|| Error("null video-format texture".into()))?;
            let value = c.input_value(0)?;
            let desired = value.as_int()?;
            let supported = {
                let scene = r.scene.borrow();
                usize::try_from(scene.system.current_driver)
                    .ok()
                    .and_then(|i| scene.system.drivers.get(i))
                    .is_some_and(|driver| driver.texture_formats.contains(&desired))
            };
            c.consume_input(0)?;
            if !(0..14).contains(&desired) {
                c.activate_output(1)?;
                return Ok(Some(BlockResult::Done));
            }
            r.scene
                .borrow_mut()
                .object_mut(target)?
                .properties
                .insert("desired_video_format".into(), value.clone());
            if supported {
                r.scene
                    .borrow_mut()
                    .object_mut(target)?
                    .properties
                    .insert("video_format".into(), value);
            }
            c.activate_output(usize::from(!supported))?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetTexture)
        | Dispatch::Legacy([0xeb123eb5, 0x5be321be], 0x10000) => {
            let target = r
                .target(c)?
                .ok_or_else(|| Error("null texture material".into()))?;
            for (slot, key) in [
                (0, "texture"),
                (1, "perspective_correction"),
                (2, "texture_address_mode"),
            ] {
                if let Some(value) = c.optional_input_value(slot)? {
                    r.scene
                        .borrow_mut()
                        .object_mut(target)?
                        .properties
                        .insert(key.into(), value);
                }
            }
        }
        Dispatch::Native(Effect::Set2dSprite)
        | Dispatch::Legacy([0x3c392558, 0x419d2680], 0x10000) => {
            let target = r.target(c)?.ok_or_else(|| Error("null 2D sprite".into()))?;
            let mask = c
                .optional_local_value(0)?
                .map(|v| v.as_word())
                .transpose()?
                .unwrap_or(0);
            let mut slot = 0;
            for (bit, key) in [(4, "position_2d"), (2, "size_2d"), (1, "source_rect")] {
                if mask & bit != 0 {
                    let value = c.input_value(slot)?;
                    slot += 1;
                    r.scene
                        .borrow_mut()
                        .object_mut(target)?
                        .properties
                        .insert(key.into(), value);
                }
            }
            r.scene
                .borrow_mut()
                .object_mut(target)?
                .properties
                .insert("homogeneous_coordinates".into(), Value::truth(true));
        }
        Dispatch::Native(Effect::SetEmissive)
        | Dispatch::Legacy([0xd1d1d1d1, 0x30303030], 0x10000) => {
            let Some(target) = r.target(c)? else {
                c.consume_input(0)?;
                c.activate_output(0)?;
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let color = c.input_value(0)?;
            if color.float_values()?.len() != 4 {
                return Err(Error("invalid emissive color".into()));
            }
            r.scene
                .borrow_mut()
                .object_mut(target)?
                .properties
                .insert("emissive".into(), color);
        }
        Dispatch::Native(Effect::SetDiffuse)
        | Dispatch::Legacy([0xe1e1e1e1, 0x1e1e1e1e], 0x10000 | 0x20000) => {
            let target = r
                .target(c)?
                .ok_or_else(|| Error("null diffuse material".into()))?;
            let color = c.input_value(0)?;
            let keep_alpha = c
                .optional_input_value(1)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            let mut color = match color.stored {
                crate::assets::parameter::StoredValue::Bytes(bytes) if bytes.len() == 16 => bytes,
                _ => return Err(Error("invalid diffuse color".into())),
            };
            let mut scene = r.scene.borrow_mut();
            let old = {
                let object = scene.object(target)?;
                if let Some(value) = object.properties.get("diffuse") {
                    value.clone()
                } else if object.local == u32::MAX && object.class == 30 {
                    Value::floats(crate::assets::parameter::COLOR, [1.0; 4])
                } else {
                    let material = scene.resources[&object.resource]
                        .source
                        .material(object.local)?
                        .ok_or_else(|| Error("diffuse target is not material".into()))?;
                    Value::floats(crate::assets::parameter::COLOR, material.diffuse)
                }
            };
            if keep_alpha && let crate::assets::parameter::StoredValue::Bytes(old) = old.stored {
                color[12..16].copy_from_slice(&old[12..16]);
            }
            let object = scene.object_mut(target)?;
            if !keep_alpha && version < 0x20000 {
                let alpha = f32::from_le_bytes(color[12..16].try_into().unwrap());
                if alpha <= 1.0 {
                    object
                        .properties
                        .insert("alpha_blend".into(), Value::truth(alpha < 1.0));
                }
            }
            object.properties.insert(
                "diffuse".into(),
                Value::bytes(crate::assets::parameter::COLOR, color),
            );
        }
        Dispatch::Native(Effect::Ui2TextV1 | Effect::Ui2TextV2)
        | Dispatch::Legacy([0x055b29fe, 0x662d5ca0], 0x10000 | 0x20000) => {
            let bind_hud = r.scene.borrow().hud_render_bindings;
            if c.input_active(1)? {
                c.consume_input(1)?;
                c.activate_output(1)?;
                if bind_hud {
                    r.scene
                        .borrow_mut()
                        .render_bindings
                        .remove(&(r.resource.into(), c.node));
                }
                return Ok(Some(BlockResult::Done));
            }
            let multiple = c.local_value(0)?.as_word()? & 256 != 0;
            let entered = c.input_active(0)?;
            if entered {
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            if let Some(target) = r.target(c)?
                && bind_hud
            {
                let map = |ids: &[u32]| {
                    ids.iter()
                        .map(|&id| r.global(id))
                        .collect::<Result<Vec<_>>>()
                };
                let binding = crate::context::RenderBinding {
                    target,
                    inputs: map(&c.behavior.input_parameters)?,
                    outputs: map(&c.behavior.output_parameters)?,
                    locals: map(&c.behavior.local_parameters)?,
                    immediate: multiple,
                };
                r.scene
                    .borrow_mut()
                    .render_bindings
                    .insert((r.resource.into(), c.node), binding);
            }
            return Ok(Some(if entered && multiple {
                BlockResult::Done
            } else {
                BlockResult::ActivateNextFrame
            }));
        }
        Dispatch::Native(Effect::SetBackgroundColor)
        | Dispatch::Legacy([0xf5faaaaa, 0xfdd5bd00], 0x10000) => {
            let color = c.input_value(0)?;
            r.scene
                .borrow_mut()
                .environment
                .insert("background_color".into(), color);
        }
        Dispatch::Native(Effect::Hide | Effect::Show)
        | Dispatch::Legacy([0xa85a213a, 0xef78d52a] | [0x31d97d82, 0x78d54d98], 0x10000) => {
            let Some(target) = r.target(c)? else {
                c.consume_input(0)?;
                c.activate_output(0)?;
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let hierarchy = c
                .optional_input_value(0)?
                .map_or(Ok(false), |v| v.boolean())?;
            r.scene
                .borrow_mut()
                .set_visibility(target, guid[0] != 0x31d97d82, hierarchy)?;
        }
        Dispatch::Native(Effect::PlayerActive)
        | Dispatch::Legacy([0x0694658d, 0x7ffd236f], 0x10000) => {
            let interface = r
                .scene
                .borrow()
                .environment
                .get("interface_mode")
                .map_or(Ok(false), |v| v.boolean())?;
            c.activate_output(usize::from(interface))?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::ShowMouseCursor)
        | Dispatch::Legacy([0x16f6368f, 0x506b60fc], 0x10000) => {
            let show = c.input_value(0)?;
            r.scene
                .borrow_mut()
                .environment
                .insert("cursor_visible".into(), show);
        }
        Dispatch::Native(Effect::SetFog) | Dispatch::Legacy([0x151aaaaa, 0xffd5bdbc], 0x20000) => {
            let values = (0..5)
                .map(|i| c.input_value(i))
                .collect::<Result<Vec<_>>>()?;
            for (key, value) in [
                "fog_mode",
                "fog_start",
                "fog_end",
                "fog_density",
                "fog_color",
            ]
            .into_iter()
            .zip(values)
            {
                r.scene.borrow_mut().environment.insert(key.into(), value);
            }
        }
        Dispatch::Native(Effect::CreateSystemFont)
        | Dispatch::Legacy([0x936334fc, 0xf243684f], 0x10000) => {
            let name = c.input_value(0)?.string()?.to_vec();
            let system = c.input_value(1)?.as_int()?;
            if system < 0 {
                return Err(Error("invalid system font index".into()));
            }
            let mut properties = std::collections::BTreeMap::new();
            for (key, slot) in [
                ("system_font", 1),
                ("weight", 2),
                ("italic", 3),
                ("underline", 4),
            ] {
                properties.insert(key.into(), c.input_value(slot)?);
            }
            for (key, slot) in [
                ("resolution", 0),
                ("full_charset", 1),
                ("render_controls", 2),
                ("dynamic", 3),
                ("size", 5),
            ] {
                properties.insert(key.into(), c.local_value(slot)?);
            }
            let dynamic = properties["dynamic"].as_word()? != 0;
            let texture = r
                .scene
                .borrow_mut()
                .create(31, name.clone(), r.resource, dynamic)?;
            r.scene.borrow_mut().object_mut(texture)?.properties = properties.clone();
            let mut scene = r.scene.borrow_mut();
            let index = if let Some(index) = scene.fonts.iter().position(|f| f.name == name) {
                scene.fonts[index] = crate::context::Font {
                    name,
                    texture,
                    properties,
                };
                index
            } else {
                scene.fonts.push(crate::context::Font {
                    name,
                    texture,
                    properties,
                });
                scene.fonts.len() - 1
            };
            drop(scene);
            c.set_output(0, Value::word(c.output_value(0)?.guid, index as u32))?;
            if c.behavior.output_parameters.len() > 1 {
                c.set_output(1, Value::object(c.output_value(1)?.guid, Some(texture)))?;
            }
        }
        Dispatch::Native(Effect::CreateFontEx)
        | Dispatch::Legacy([0x260e4eb0, 0x0e256b90], 0x10000) => {
            let name = c.input_value(0)?.string()?.to_vec();
            let texture = c
                .input_value(1)?
                .object_id()?
                .ok_or_else(|| Error("null texture font texture".into()))?;
            let mut properties = std::collections::BTreeMap::new();
            for (key, slot) in [
                ("characters", 2),
                ("proportional", 3),
                ("bounds", 4),
                ("first_character", 5),
                ("coordinates", 6),
            ] {
                properties.insert(key.into(), c.input_value(slot)?);
            }
            let mut scene = r.scene.borrow_mut();
            scene.object(texture)?;
            let index = if let Some(index) = scene.fonts.iter().position(|f| f.name == name) {
                scene.fonts[index] = crate::context::Font {
                    name,
                    texture,
                    properties,
                };
                index
            } else {
                scene.fonts.push(crate::context::Font {
                    name,
                    texture,
                    properties,
                });
                scene.fonts.len() - 1
            };
            drop(scene);
            c.set_output(0, Value::word(c.output_value(0)?.guid, index as u32))?;
        }
        Dispatch::Native(Effect::SetFontProperties)
        | Dispatch::Legacy([0xdacfbd61, 0x7a6e65e7], 0x10000) => {
            let index = c.input_value(0)?.as_int()?;
            let mut properties = std::collections::BTreeMap::new();
            for (key, slot) in [
                ("leading", 1),
                ("scale", 2),
                ("italic_offset", 3),
                ("start_color", 4),
                ("end_color", 5),
                ("shadow_color", 6),
                ("shadow_angle", 7),
                ("shadow_distance", 8),
                ("shadow_scale", 9),
                ("material", 10),
            ] {
                if let Some(value) = c.optional_input_value(slot)? {
                    properties.insert(key.into(), value);
                }
            }
            properties.insert("text_properties".into(), c.local_value(0)?);
            if let Some(font) = usize::try_from(index).ok().and_then(|i| {
                r.scene.borrow_mut().fonts.get_mut(i).map(|f| {
                    f.properties.extend(properties);
                    true
                })
            }) {
                let _ = font;
            }
        }
        Dispatch::Native(Effect::Set2Material)
        | Dispatch::Legacy([0x3f7e5bff, 0x02326a71], 0x10000) => {
            let target = r.target(c)?.ok_or_else(|| Error("null 2D entity".into()))?;
            let material = c.input_value(0)?;
            r.scene
                .borrow_mut()
                .object_mut(target)?
                .properties
                .insert("material".into(), material);
        }
        _ => return Ok(None),
    }
    c.consume_input(0)?;
    c.activate_output(0)?;
    Ok(Some(BlockResult::Done))
}
