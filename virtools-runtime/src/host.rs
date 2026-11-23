//! Capabilities supplied by an application around the generic runtime.
use crate::{
    Error, Result,
    behavior::{BlockContext, BlockResult, FlowPoint},
    parameters::ParameterContext,
    session::SharedScene,
};

mod mechanisms;
pub use mechanisms::GameplayRuntimeStats;
pub(crate) use mechanisms::execute_mechanism;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    Load,
    Attach,
    Reset,
    Activate,
    Deactivate,
    Delete,
}
pub enum Command {
    Send(crate::session::Message),
    ActivateInput { behavior: u32, slot: usize },
    ActivateOutput { behavior: u32, slot: usize },
}
pub struct RuntimeContext<'a> {
    pub resource: &'a str,
    pub scene: &'a SharedScene,
    pub parameters: &'a ParameterContext,
}
impl RuntimeContext<'_> {
    pub fn global(&self, local: u32) -> Result<u32> {
        self.scene.borrow().resolve(self.resource, local)
    }
    pub fn owner(&self, node: u32) -> Result<u32> {
        self.scene.borrow().behavior_owner(self.resource, node)
    }
    /// Append a live input to a building block with a script-owned value.
    /// Registration follows the value-then-input order of the BML hook.
    pub fn append_behavior_input(
        &self,
        script: u32,
        node: u32,
        name: &[u8],
        value: crate::assets::parameter::Value,
    ) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        let script = scene.resolve(self.resource, script)?;
        let node = scene.resolve(self.resource, node)?;
        if scene.object(script)?.class != 8 || scene.object(node)?.class != 8 {
            return Err(Error("behavior parameters require behavior owners".into()));
        }
        let dynamic = scene.object(script)?.dynamic;
        let source = scene.create(45, name.to_vec(), self.resource, dynamic)?;
        let input = scene.create(2, name.to_vec(), self.resource, dynamic)?;
        let guid = value.guid;
        self.parameters.insert(source, value)?;
        self.parameters.insert_direct_input(input, source, guid)?;
        scene.append_behavior_parameter(script, source, false)?;
        scene.append_behavior_parameter(node, input, true)
    }
    pub fn target(&self, c: &BlockContext<'_>) -> Result<Option<u32>> {
        if let Some(id) = c.behavior.target {
            c.target_parameter(id)
        } else {
            self.owner(c.node).map(Some)
        }
    }
    /// World-space point used by proximity tests. Barycenter mode follows
    /// the authored object class and geometry.
    pub fn object_position(&self, id: u32, barycenter: bool) -> Result<[f32; 3]> {
        let scene = self.scene.borrow();
        let object = scene.object(id)?;
        let matrix = scene.matrix(id)?;
        if barycenter {
            if object.class == 40 {
                let bounds = scene.bounding_box(id, false)?;
                return Ok(std::array::from_fn(|i| (bounds[i] + bounds[i + 3]) * 0.5));
            }
            if let Some(mesh) = object.current_mesh {
                let vertices = &scene.mesh(mesh)?.0.positions;
                let mut sum = [0.0; 3];
                for vertex in vertices {
                    for axis in 0..3 {
                        sum[axis] += vertex[axis];
                    }
                }
                if !vertices.is_empty() {
                    let factor = 1.0 / vertices.len() as f32;
                    sum.iter_mut().for_each(|axis| *axis *= factor);
                }
                return Ok(crate::context::point(matrix, sum));
            }
        }
        Ok([matrix[3][0], matrix[3][1], matrix[3][2]])
    }
}
/// Host callbacks may read parameters before mutably borrowing the scene.
/// No scene borrow is held by the runtime while calling these methods.
pub trait Host {
    fn execute(
        &mut self,
        context: &mut BlockContext<'_>,
        runtime: &RuntimeContext<'_>,
    ) -> Result<BlockResult>;
    /// Optionally handle a primitive delegated to application overrides.
    /// Returning None resumes the normal dispatch.
    fn override_block(
        &mut self,
        _context: &mut BlockContext<'_>,
        _runtime: &RuntimeContext<'_>,
    ) -> Result<Option<BlockResult>> {
        Ok(None)
    }
    /// Manager callbacks enqueue graph signals at their actual callback phase.
    fn commands(&mut self) -> Vec<Command> {
        Vec::new()
    }
    /// Called once per loaded resource, before its primitive Load callbacks.
    fn loaded(&mut self, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    /// Called after primitive Load callbacks and insertion into the scene.
    fn after_load(&mut self, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    /// Observe individual signals beyond the events declared in the native asset.
    fn trace_unbound_flow(&self) -> bool {
        true
    }
    /// Called when execution reaches an output port or connection.
    fn flow(&mut self, _point: FlowPoint, _runtime: &RuntimeContext<'_>) -> Result<()> {
        Ok(())
    }
    fn lifecycle(
        &mut self,
        _event: Lifecycle,
        _context: &mut BlockContext<'_>,
        _runtime: &RuntimeContext<'_>,
    ) -> Result<()> {
        Ok(())
    }
    fn preprocess(
        &mut self,
        _input: &dyn crate::FrameInput,
        _scene: &SharedScene,
        _parameters: &ParameterContext,
    ) -> Result<()> {
        Ok(())
    }
    fn postprocess(
        &mut self,
        _input: &dyn crate::FrameInput,
        _scene: &SharedScene,
        _parameters: &ParameterContext,
    ) -> Result<()> {
        Ok(())
    }
    fn destroyed(
        &mut self,
        _objects: &[u32],
        _scene: &SharedScene,
        _parameters: &ParameterContext,
    ) -> Result<()> {
        Ok(())
    }
}
pub struct RejectHost;
impl Host for RejectHost {
    fn execute(&mut self, c: &mut BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<BlockResult> {
        Err(Error(format!(
            "unsupported host building block {:?} version {:?} at {}:{}",
            c.behavior.prototype, c.behavior.version, r.resource, c.node
        )))
    }
}
