//! Which `constant` buffers can be uniform buffers, and how they are declared.

use super::*;
use crate::ir::Resource;

impl Emitter {
    pub(super) fn parameter_storage(&self, parameter: ValueId) -> StorageClass {
        match self.uniform_parameters.contains(&parameter) {
            true => StorageClass::Uniform,
            false => StorageClass::StorageBuffer,
        }
    }

    /// The size of the one structure `resource` holds, if the shader uses it
    /// in no way a uniform buffer rules out.
    pub(super) fn uniform_size(
        &self,
        function: &Function,
        resource: &Resource,
        pointee: &Type,
    ) -> Option<u32> {
        let parameter = function.parameters.get(resource.argument as usize)?;
        let Type::Pointer {
            space: AddressSpace::Constant,
            ..
        } = &parameter.ty
        else {
            return None;
        };
        let Type::Struct(structure) = pointee else {
            return None;
        };
        let mut small = BTreeSet::new();
        small_storage_widths(pointee, &mut small);
        let suitable = self.target.uniform_buffers
            && resource.access == Access::Read
            && resource.argument_offset.is_none()
            && resource.count == 1
            && small.is_empty()
            && (1..=MAX_UNIFORM_SIZE).contains(&structure.size)
            && reads_one_element(function, parameter.value);
        suitable.then_some(structure.size)
    }

    /// The pointer type of a uniform block holding one `pointee`.
    ///
    /// It is an array of one, so an access chain into it is spelled exactly as
    /// one into [`Self::buffer_type`]'s runtime array, which a uniform block
    /// may not hold.
    pub(super) fn uniform_type(&mut self, pointee: &Type) -> Result<u32, TranslateError> {
        let element = self.type_id(pointee)?;
        let one = self.constant(&Type::u32(), 1)?;
        let array = self.builder.id();
        self.builder.type_array_id(Some(array), element, one);
        self.builder.decorate(
            array,
            Decoration::ArrayStride,
            [SpirvOperand::LiteralBit32(type_stride(pointee)?)],
        );
        let block = self.builder.id();
        self.builder.type_struct_id(Some(block), [array]);
        self.builder
            .decorate(block, Decoration::Block, std::iter::empty::<SpirvOperand>());
        self.builder.member_decorate(
            block,
            0,
            Decoration::Offset,
            [SpirvOperand::LiteralBit32(0)],
        );
        Ok(self
            .builder
            .type_pointer(None, StorageClass::Uniform, block))
    }
}

/// Whether `parameter` is only ever read through, and only at its first
/// element: no stepping to a second one, and no pointer into it chosen between
/// others, which would need the storage class both share.
fn reads_one_element(function: &Function, parameter: ValueId) -> bool {
    let first = |index: &Operand| matches!(index, Operand::Integer { value: 0, .. });
    let mut derived = vec![parameter];
    let mut at = 0;
    while let Some(&pointer) = derived.get(at) {
        at += 1;
        let this = Operand::Value(pointer);
        for block in &function.blocks {
            if terminator_operands(&block.terminator).contains(&&this) {
                return false;
            }
            for instruction in &block.instructions {
                if !instruction_operands(&instruction.kind).contains(&&this) {
                    continue;
                }
                let steps = match &instruction.kind {
                    InstructionKind::Load { .. } => continue,
                    InstructionKind::FieldAddress { .. } => false,
                    InstructionKind::ElementAddress { index, .. } => !first(index),
                    InstructionKind::BufferAddress { indices, .. } => {
                        !indices.first().is_some_and(first)
                    }
                    _ => return false,
                };
                if steps && pointer == parameter {
                    return false;
                }
                derived.extend(instruction.result);
            }
        }
    }
    true
}
