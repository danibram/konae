use wirm::{
    Module,
    ir::types::{DataSegment, DataSegmentKind, InitInstr, Value},
    wasmparser::Operator,
};

fn offset(segment: &DataSegment) -> Option<usize> {
    let DataSegmentKind::Active {
        memory_index: 0,
        offset_expr,
    } = &segment.kind
    else {
        return None;
    };
    match offset_expr.exprs.as_slice() {
        [InitInstr::Value(Value::I32(n))] => usize::try_from(*n).ok(),
        _ => None,
    }
}

// Wizer emits thousands of small writes. Only bridge gaps known to be zero in
// the fresh local memory. Leave layouts with observable segment indices alone.
pub fn compact(module: &mut Module<'_>) {
    let Some(memory) = module.memories.iter().next() else {
        return;
    };
    if memory.unwrap_local().is_err() || memory.ty.memory64 {
        return;
    }
    let mut end = 0;
    for segment in &module.data {
        let Some(start) = offset(segment) else { return };
        if start < end {
            return;
        }
        end = start + segment.data.len();
    }
    for function in module
        .functions
        .iter()
        .filter_map(|f| f.unwrap_local().ok())
    {
        if function.body.instructions.get_ops().iter().any(|op| {
            matches!(
                op,
                Operator::MemoryInit { .. }
                    | Operator::DataDrop { .. }
                    | Operator::ArrayNewData { .. }
                    | Operator::ArrayInitData { .. }
            )
        }) {
            return;
        }
    }

    // Keep sparse regions sparse. At most 64 bytes of padding per removed write.
    module.data.dedup_by(|next, prev| {
        let distance = offset(next).unwrap() - offset(prev).unwrap();
        if distance - prev.data.len() > 64 {
            return false;
        }
        prev.data.resize(distance, 0);
        prev.data.append(&mut next.data);
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use wirm::ir::types::InitExpr;

    fn snapshot() -> Module<'static> {
        // One local, zero-initialized memory with a one-page minimum.
        let mut module = Module::parse(b"\0asm\x01\0\0\0\x05\x03\x01\0\x01", false, false).unwrap();
        for start in [2, 4, 5, 71] {
            module.add_data(DataSegment {
                kind: DataSegmentKind::Active {
                    memory_index: 0,
                    offset_expr: InitExpr::new(vec![InitInstr::Value(Value::I32(start))]),
                },
                data: vec![start as u8],
                tag: None,
            });
        }
        module
    }

    #[test]
    fn adjacent_writes_preserve_offsets_and_zeroes() {
        let mut module = snapshot();
        compact(&mut module);
        assert_eq!(module.data.len(), 2);
        assert_eq!(offset(&module.data[0]), Some(2));
        assert_eq!(module.data[0].data, [2, 0, 4, 5]);
        assert_eq!(offset(&module.data[1]), Some(71));
        assert_eq!(module.data[1].data, [71]);
    }

    #[test]
    fn skips_all_writes_if_any_segment_overlaps_or_is_passive() {
        let mut module = snapshot();
        module.data[1].data.push(0xff);
        compact(&mut module);
        assert_eq!(module.data.len(), 4);
        let mut module = snapshot();
        module.data[3].kind = DataSegmentKind::Passive;
        compact(&mut module);
        assert_eq!(module.data.len(), 4);
    }
}
