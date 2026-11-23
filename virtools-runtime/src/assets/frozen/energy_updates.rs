//! Bind arithmetic and data-array access at the original Energy graph positions.
use super::{Graph, Image, SceneResource};
use crate::assets::{
    behavior::Behavior,
    effect_contract::contract,
    parameter::{COMP_OPERATOR, Guid, INT, Parameter},
};
use ballance_runtime::{
    effect::Effect,
    energy::{Action, Change, Field, LifeCheck},
    machines,
};

const ADD: Guid = [0x33cc6b49, 0x3589282b];
const SUBTRACT: Guid = [0x67641171, 0x6499077a];
const MULTIPLY: Guid = [0x38996b85, 0x334e35c2];

type Site = (u32, Action);

pub(super) fn bind(resource: &SceneResource, graph: &Graph, image: &mut Image) {
    let authored = Authored { resource, graph };
    let grant = authored
        .scope(&[b"Gameplay_Energy", b"add Life"])
        .and_then(|scope| authored.grant(scope));
    let spend = authored
        .scope(&[b"Gameplay_Ingame", b"BallManager", b"Deactivate Ball"])
        .and_then(|scope| authored.spend(scope));
    let display = authored
        .scope(&[b"Gameplay_Energy", b"sub Life"])
        .and_then(|scope| authored.display(scope));
    let award = authored
        .scope(&[b"P_Extra_Point_MF Script"])
        .and_then(|scope| authored.award(scope));
    for (slot, rule) in grant
        .into_iter()
        .flatten()
        .chain(spend.into_iter().flatten())
        .chain(display.into_iter().flatten())
        .chain(award.into_iter().flatten())
    {
        if let Some((_, action)) = image.actions.iter_mut().find(|(node, _)| *node == slot) {
            *action = machines::Action::Energy(rule);
        }
    }
}

struct Authored<'a> {
    resource: &'a SceneResource,
    graph: &'a Graph,
}

impl Authored<'_> {
    fn grant(&self, scope: &Behavior) -> Option<[Site; 3]> {
        let field = Field::Lives;
        let change = Change::GrantLife;
        let (apply, store, previous, one) = self.update(scope, field, ADD)?;
        let read = self.previous(scope, apply)?;
        let output = self
            .cell(read, Effect::GetCell, field)?
            .output_parameters
            .first()
            .copied()?;
        self.alias(output, previous)?;
        (self.word(one, INT)? == 1).then_some([
            (read, Action::Read(field)),
            (apply, Action::Apply(change)),
            (store, Action::Commit(change)),
        ])
    }

    fn spend(&self, scope: &Behavior) -> Option<[Site; 4]> {
        let field = Field::Lives;
        let change = Change::SpendLife;
        let (apply, store, previous, one) = self.update(scope, field, SUBTRACT)?;
        let (read, check, source) = self.life_check(scope, 5)?;
        self.alias(source, previous)?;
        (self.word(one, INT)? == 1).then_some([
            (read, Action::Read(field)),
            (check, Action::Check(LifeCheck::CanRespawn)),
            (apply, Action::Apply(change)),
            (store, Action::Commit(change)),
        ])
    }

    fn display(&self, scope: &Behavior) -> Option<[Site; 2]> {
        let (read, check, _) = self.life_check(scope, 6)?;
        Some([
            (read, Action::Read(Field::Lives)),
            (check, Action::Check(LifeCheck::UpdateDisplay)),
        ])
    }

    fn award(&self, scope: &Behavior) -> Option<[Site; 4]> {
        let field = Field::Points;
        let change = Change::AwardPoints;
        let (apply, store, previous, amount) = self.update(scope, field, ADD)?;
        let read = self.previous(scope, apply)?;
        let output = *self
            .cell(read, Effect::GetCell, field)?
            .output_parameters
            .first()?;
        self.alias(output, previous)?;
        let reward = self.previous(scope, read)?;
        let (_, _, output) = self.arithmetic(reward, MULTIPLY)?;
        self.alias(output, amount)?;
        Some([
            (reward, Action::RewardAmount),
            (read, Action::Read(field)),
            (apply, Action::Apply(change)),
            (store, Action::Commit(change)),
        ])
    }

    fn update(
        &self,
        scope: &Behavior,
        field: Field,
        operator: Guid,
    ) -> Option<(u32, u32, u32, u32)> {
        let (store, block) = self.find_cell(scope, Effect::SetCell, field)?;
        let apply = self.previous(scope, store)?;
        let (previous, amount, result) = self.arithmetic(apply, operator)?;
        self.alias(result, *block.input_parameters.get(2)?)?;
        Some((apply, store, previous, amount))
    }

    fn life_check(&self, scope: &Behavior, operator: u32) -> Option<(u32, u32, u32)> {
        let (read, block) = self.find_cell(scope, Effect::GetCell, Field::Lives)?;
        let result = *block.output_parameters.first()?;
        self.data(result, INT)?;
        let mut matching = scope.children.iter().copied().filter(|&id| {
            self.graph.behaviors[&id].prototype == Some(contract(Effect::Test).0)
                && self.previous(scope, id) == Some(read)
        });
        let check = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        let test = self.block(check, Effect::Test)?;
        let &[op, lives, zero] = test.input_parameters.as_slice() else {
            return None;
        };
        self.alias(result, lives)?;
        (self.word(op, COMP_OPERATOR)? == operator && self.word(zero, INT)? == 0)
            .then_some((read, check, result))
    }

    fn name(&self, id: u32) -> &[u8] {
        &self.resource.document.objects[id as usize].name
    }

    fn scope(&self, path: &[&[u8]]) -> Option<&Behavior> {
        let (root, path) = path.split_first()?;
        let mut block = self
            .graph
            .behaviors
            .iter()
            .find(|&(&id, _)| self.name(id) == *root)?
            .1;
        for &name in path {
            let id = block.children.iter().find(|&&id| self.name(id) == name)?;
            block = &self.graph.behaviors[id];
        }
        block.prototype.is_none().then_some(block)
    }

    fn previous(&self, scope: &Behavior, id: u32) -> Option<u32> {
        let port = self.graph.behaviors.get(&id)?.input_ports.first()?;
        let mut sources = scope.links.iter().filter_map(|link| {
            let edge = &self.graph.links[link];
            (edge.destination_port == Some(*port)).then_some(edge)
        });
        let edge = sources.next()?;
        if sources.next().is_some() || edge.initial_delay != 0 {
            return None;
        }
        let source = edge.source_port?;
        scope
            .children
            .iter()
            .copied()
            .find(|id| self.graph.behaviors[id].output_ports.first() == Some(&source))
    }

    fn block(&self, id: u32, effect: Effect) -> Option<&Behavior> {
        let block = self.graph.behaviors.get(&id)?;
        (block.prototype.zip(block.version) == Some(contract(effect))).then_some(block)
    }

    fn arithmetic(&self, node: u32, operator: Guid) -> Option<(u32, u32, u32)> {
        let block = self.block(node, Effect::Op)?;
        let &[a, b] = block.input_parameters.as_slice() else {
            return None;
        };
        let &[result] = block.output_parameters.as_slice() else {
            return None;
        };
        let &[_, op_a, op_b] = block.local_parameters.as_slice() else {
            return None;
        };
        for (slot, expected) in [(op_a, operator[0]), (op_b, operator[1])] {
            self.data(slot, INT)?;
            if self.resource.parameters.value(slot).ok()?.as_word().ok()? != expected {
                return None;
            }
        }
        self.data(self.source(a)?, INT)?;
        self.data(self.source(b)?, INT)?;
        self.data(result, INT)?;
        Some((a, b, result))
    }

    fn find_cell(
        &self,
        scope: &Behavior,
        effect: Effect,
        field: Field,
    ) -> Option<(u32, &Behavior)> {
        let mut cells = scope
            .children
            .iter()
            .filter_map(|&id| Some((id, self.cell(id, effect, field)?)));
        let cell = cells.next()?;
        cells.next().is_none().then_some(cell)
    }

    fn cell(&self, node: u32, effect: Effect, field: Field) -> Option<&Behavior> {
        let block = self.block(node, effect)?;
        let target = block.target?;
        let array = self
            .resource
            .parameters
            .value(target)
            .ok()?
            .object_id()
            .ok()?;
        let energy = match array {
            Some(array) => self.name(array) == b"Energy",
            None => self.name(self.source(target)?) == b"Energy Array",
        };
        (energy
            && self.word(*block.input_parameters.first()?, INT)? == 0
            && self.word(*block.input_parameters.get(1)?, INT)? == field.column() as u32)
            .then_some(block)
    }

    fn source(&self, id: u32) -> Option<u32> {
        match self.resource.parameters.entries.get(&id)? {
            Parameter::Input {
                source,
                shared: false,
                disabled: false,
                ..
            } => *source,
            _ => None,
        }
    }

    fn data(&self, id: u32, guid: Guid) -> Option<&[u32]> {
        match self.resource.parameters.entries.get(&id)? {
            Parameter::Data {
                value,
                destinations,
            } if value.guid == guid => Some(destinations),
            _ => None,
        }
    }

    fn alias(&self, output: u32, input: u32) -> Option<()> {
        let target = self.source(input)?;
        (target == output || self.data(output, INT)?.contains(&target)).then_some(())
    }

    fn word(&self, input: u32, guid: Guid) -> Option<u32> {
        self.data(self.source(input)?, guid)?;
        self.resource.parameters.value(input).ok()?.as_word().ok()
    }
}
