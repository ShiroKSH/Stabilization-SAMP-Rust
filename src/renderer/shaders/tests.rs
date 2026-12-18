use super::*;

const MOV: [u32; 5] = [0xffff0200, 0x02000001, 0x800f0800, 0xa0e40003, 0xffff];

fn annotated(id: u32) -> Vec<u32> {
    let mut code = vec![MOV[0], 0x0002fffe, id, u32::MAX];
    code.extend_from_slice(&MOV[1..]);
    code
}

#[test]
fn comments_are_opaque_and_truncation_is_rejected() {
    let plain = Program::decode(None, Some(&MOV)).unwrap().pixel.unwrap();
    assert_eq!(plain.constants, [3]);
    let code = annotated(0xdeadbeef);
    let trimmed = Program::decode(None, Some(&code)).unwrap().pixel.unwrap();
    assert_eq!(trimmed.body, plain.body);
    for n in 0..code.len() {
        assert!(Program::decode(None, Some(&code[..n])).is_none());
    }
    let mut trailing = code;
    trailing.push(0);
    assert!(Program::decode(None, Some(&trailing)).is_none());
}

#[test]
fn malformed_programs_and_unsupported_registers_fall_back() {
    for (index, word) in [
        (0, 0xffff0300),
        (0, 0xfffe0200),
        (0, 0xffff0100),
        (1, 0x7ffffffe),
        (1, 0x12000001),
        (1, 0x0f000001),
        (1, 0x02000026),
        (2, 0x800f0801),
        (2, 0x80070800),
        (3, 0xa0e42003),
        (3, 0xa0e40020),
        (3, 0xa0e407ff),
    ] {
        let mut code = MOV;
        code[index] = word;
        assert!(Program::decode(None, Some(&code)).is_none(), "{code:x?}");
    }
    for prefix in [
        vec![0x05000051, 0xa00f0000, f32::NAN.to_bits(), 0, 0, 0],
        vec![0x0200001f, 0x90000000, 0xa00f0802],
        vec![0; 128],
        vec![0; tokens::MAX_WORDS],
    ] {
        let mut code = vec![MOV[0]];
        code.extend(prefix);
        code.extend_from_slice(&MOV[1..]);
        assert!(Program::decode(None, Some(&code)).is_none());
    }
}

#[test]
fn fixed_pixel_input_requires_a_complete_diffuse_output() {
    let mut vertex = [
        0xfffe0200, 0x02000001, 0xc00f0000, 0xa0e40000, 0x02000001, 0xd00f0000, 0xa0e40001, 0xffff,
    ];
    let valid = Program::decode(Some(&vertex), None).unwrap();
    assert!(valid.custom_vertex() && !valid.custom_pixel());
    assert!(!valid.outputs_uv(0) && !valid.outputs_uv(1));
    assert!(Program::decode(None, None).is_none());
    assert!(Program::decode(Some(&vertex), Some(&[])).is_none());
    vertex[5] = 0xd0070000;
    assert!(Program::decode(Some(&vertex), None).is_none());
    vertex[5] = 0xe0030000;
    assert!(Program::decode(Some(&vertex), None).is_none());
}

#[test]
fn conditional_outputs_must_be_written_on_each_path() {
    let condition = [0x01000028, 0xe0e40802];
    let write = &MOV[1..4];
    let stage = |parts: &[&[u32]]| {
        let mut words = vec![MOV[0]];
        for part in parts {
            words.extend_from_slice(part);
        }
        words.push(0xffff);
        Program::decode(None, Some(&words)).and_then(|p| p.pixel)
    };
    let yes = stage(&[&condition, write, &[42], write, &[43]]).unwrap();
    assert_eq!(
        (yes.constants.as_slice(), yes.booleans.as_slice()),
        (&[3][..], &[2][..])
    );
    let immediate = [0x0200002f, 0xe00f0802, 1];
    let fixed = stage(&[&immediate, &condition, write, &[42], write, &[43]]).unwrap();
    assert!(fixed.booleans.is_empty());
    assert!(fixed.body.contains("if (true)"));
    assert!(stage(&[&condition, write, &[43]]).is_none());
    assert!(stage(&[&condition, write, &[42, 43]]).is_none());
    assert!(stage(&[write, &condition]).is_none());
    assert!(stage(&[write, &[43]]).is_none());
    assert!(stage(&[write, &[42]]).is_none());
    assert!(stage(&[write, &condition, &[42, 42, 43]]).is_none());
    assert!(stage(&[write, &condition, &[43]]).is_some());
    assert!(stage(&[&condition, write, &[42], &condition, write, &[43, 43]]).is_none());
    assert!(stage(&[write, &condition.repeat(8), &[43; 8]]).is_some());
    assert!(stage(&[write, &condition.repeat(9), &[43; 9]]).is_none());
    assert!(stage(&[write, &[condition[0], condition[1] + 14], &[43]]).is_none());
}

#[test]
fn comparison_branches_validate_operands_and_operator() {
    for mode in 0..=7 {
        let mut code = vec![MOV[0], 0x02000029 | (mode << 16), 0xa0000000, 0xa0550001];
        code.extend_from_slice(&MOV[1..4]);
        code.push(42);
        code.extend_from_slice(&MOV[1..4]);
        code.extend([43, 0xffff]);
        assert_eq!(
            Program::decode(None, Some(&code)).is_some(),
            (1..=6).contains(&mode)
        );
        code[2] = 0xa0e40000;
        assert!(Program::decode(None, Some(&code)).is_none());
    }
}

#[test]
fn byte_count_must_be_bounded_aligned_and_stable() {
    for bytes in [0, 4, 7, 11, 16388, u32::MAX] {
        assert!(
            words(|ptr, len| {
                assert!(ptr.is_null());
                *len = bytes;
                Ok(())
            })
            .is_err()
        );
    }
    assert!(
        words(|ptr, len| {
            *len = if ptr.is_null() { 16 } else { 8 };
            Ok(())
        })
        .is_err()
    );
}

#[test]
fn fixed_pipeline_is_precompiled_and_runtime_stages_are_device_local() {
    use crate::renderer::{Driver, Renderer, compiler::INVOCATIONS};
    let before = INVOCATIONS.get();
    let mut gpu = Renderer::new(Driver::Warp, 64, 32).unwrap();
    gpu.set_ambient_occlusion(25).unwrap();
    let mut other = Renderer::with_samples(Driver::Warp, 64, 32, 2).unwrap();
    other.set_ambient_occlusion(25).unwrap();
    assert_eq!(INVOCATIONS.get(), before);
    let mut v = vec![
        0xfffe0200, 0x02000001, 0xc00f0000, 0xa0e40000, 0x02000001, 0xd00f0000, 0xa0e40001, 0xffff,
    ];
    let mut p = MOV.to_vec();
    let mut cache = Cache::default();
    let a = cache
        .find(Some(v.clone()), Some(p.clone()))
        .unwrap()
        .unwrap();
    let fixed_output = cache.find(Some(v.clone()), None).unwrap().unwrap();
    let fixed_input = cache.find(None, Some(p.clone())).unwrap().unwrap();
    assert!(!Arc::ptr_eq(&a.vs, &fixed_output.vs));
    assert!(!Arc::ptr_eq(&a.ps, &fixed_input.ps));
    p[3] = 0xa0e40004;
    let b = cache
        .find(Some(v.clone()), Some(p.clone()))
        .unwrap()
        .unwrap();
    v[6] = 0xa0e40002;
    let c = cache
        .find(Some(v.clone()), Some(p.clone()))
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&a.vs, &b.vs) && !Arc::ptr_eq(&a.ps, &b.ps));
    assert!(Arc::ptr_eq(&b.ps, &c.ps) && !Arc::ptr_eq(&b.vs, &c.vs));
    let resources = gpu.assets();
    for pair in [&a, &c] {
        assert!(pair.pending());
        for job in pair.jobs().into_iter().flatten() {
            job.prepare(&resources);
            job.ready().unwrap();
        }
    }
    assert!(!b.pending());
    assert!(b.jobs().iter().all(Option::is_none));
    assert!(b.ready_on(&resources) && !b.ready_on(&other.assets()));
    assert_eq!(INVOCATIONS.get() - before, 4);
    assert!(fixed_output.pending() && fixed_input.pending());
    cache.reset();
    assert!(
        cache
            .find(Some(v), Some(p))
            .unwrap()
            .unwrap()
            .ready_on(&resources)
    );
}

#[test]
fn bytecode_cache_reuses_only_exact_pairs_and_recovers_after_pressure() {
    let mut cache = Cache::default();
    let mut pinned: Vec<_> = (0..MAX_PROGRAMS)
        .map(|n| {
            cache
                .find(None, Some(annotated(n as u32)))
                .unwrap()
                .unwrap()
        })
        .collect();
    cache.reset();
    let hit = cache.find(None, Some(annotated(0))).unwrap().unwrap();
    assert!(Arc::ptr_eq(&pinned[0], &hit));
    assert!(!Arc::ptr_eq(&pinned[1], &hit));
    assert!(
        cache
            .find(Some(vec![0]), Some(annotated(0)))
            .unwrap()
            .is_none()
    );
    assert!(cache.find(None, Some(MOV.to_vec())).is_err());
    pinned.pop();
    let new = cache.find(None, Some(MOV.to_vec())).unwrap().unwrap();
    assert!(!Arc::ptr_eq(&new, &hit));
    assert_eq!(cache.programs.len(), MAX_PROGRAMS);
}

#[test]
fn depth_register_requires_a_scalar_and_a_write_on_each_path() {
    let vertex = [
        0xfffe0300, 0x0200001f, 0x80000000, 0xe00f0000, 0x02000001, 0xe00f0000, 0xa0e40000, 0xffff,
    ];
    let write = [0x02000001, 0x900f0800, 0xa0000007];
    let condition = [0x01000028, 0xe0e40802];
    let depth = |sm3: bool, parts: &[&[u32]]| {
        let mut words = vec![if sm3 { 0xffff0300 } else { MOV[0] }];
        words.extend_from_slice(&MOV[1..4]);
        for part in parts {
            words.extend_from_slice(part);
        }
        words.push(0xffff);
        Program::decode(sm3.then_some(&vertex[..]), Some(&words))
    };
    assert!(!depth(false, &[]).unwrap().writes_depth());
    assert!(depth(false, &[&write]).unwrap().writes_depth());
    assert!(depth(false, &[&write, &write]).is_none());
    assert!(depth(false, &[&condition, &write, &[42], &write, &[43]]).is_none());
    assert!(
        depth(true, &[&condition, &write, &[42], &write, &[43]])
            .unwrap()
            .writes_depth()
    );
    assert!(depth(true, &[&condition, &write, &[43]]).is_none());
    for (i, word) in [
        (1, 0x90010800),
        (1, 0x900f0801),
        (2, 0xa0e40007),
        (2, 0xa1000007),
    ] {
        let mut invalid = write;
        invalid[i] = word;
        assert!(depth(false, &[&invalid]).is_none());
    }
}

fn repeat_stage(parts: &[&[u32]]) -> Option<tokens::Stage> {
    let mut code = vec![MOV[0]];
    for part in parts {
        code.extend_from_slice(part);
    }
    code.push(0xffff);
    Program::decode(None, Some(&code))?.pixel
}

#[test]
fn nested_repeat_budget_counts_both_runtime_and_literal_iterations() {
    let write = &MOV[1..4];
    let begin = [0x01000026, 0xf0e40003];
    let local = |n| [0x05000030, 0xf00f0003, n, 0, 1, 0];
    let nested = begin.repeat(4);
    let code = repeat_stage(&[write, &nested, &[0, 39, 39, 39, 39]]).unwrap();
    assert_eq!(code.integers, [3]);
    assert!(code.within_budget(&[4; 16]));
    assert!(!code.within_budget(&[8; 16]));
    assert!(!code.within_budget(&[255; 16]));
    assert!(repeat_stage(&[&local(8), write, &nested, &[0, 39, 39, 39, 39]]).is_none());
    assert!(
        repeat_stage(&[&local(4), write, &nested, &[0, 39, 39, 39, 39]])
            .unwrap()
            .integers
            .is_empty()
    );
    assert!(repeat_stage(&[write, &begin.repeat(5), &[0, 39, 39, 39, 39, 39]]).is_none());
    let siblings = repeat_stage(&[write, &begin, &[0, 39], &begin, &[0, 39]]).unwrap();
    assert!(siblings.within_budget(&[255; 16]));
    for count in [256, u32::MAX] {
        assert!(repeat_stage(&[&local(count), write, &begin, &[0, 39]]).is_none());
    }
}

#[test]
fn loops_must_close_at_the_same_branch_depth_and_preserve_required_outputs() {
    let write = &MOV[1..4];
    let begin = [0x01000026, 0xf0e40003];
    let branch = [0x01000028, 0xe0e40801];
    let no = [0x05000030, 0xf00f0003, 0, 0, 1, 0];
    let yes = [0x05000030, 0xf00f0003, 1, 0, 1, 0];
    assert!(repeat_stage(&[write, &begin, &branch, &[44, 43, 39]]).is_some());
    assert!(repeat_stage(&[&yes, &begin, write, &[39]]).is_some());
    assert!(repeat_stage(&[&no, &begin, write, &[39]]).is_none());
    assert!(repeat_stage(&[&begin, write, &[39]]).is_none());
    assert!(repeat_stage(&[&yes, &begin, &[44], write, &[39]]).is_none());
    assert!(repeat_stage(&[write, &begin, &branch, &[39, 43]]).is_none());
    assert!(repeat_stage(&[write, &branch, &begin, &[43, 39]]).is_none());
    assert!(repeat_stage(&[write, &branch, &begin, &[42, 39, 43]]).is_none());
    assert!(repeat_stage(&[write, &begin, &[29]]).is_none());
    assert!(repeat_stage(&[write, &[44]]).is_none());
    assert!(repeat_stage(&[write, &[39]]).is_none());
    assert!(repeat_stage(&[write, &begin]).is_none());
    assert!(repeat_stage(&[write, &[0x01000026, 0xf0e40010, 39]]).is_none());
    assert!(repeat_stage(&[&yes, &yes, write]).is_none());
    assert!(repeat_stage(&[write, &yes]).is_none());
}

#[test]
fn relative_vertex_reads_require_initialized_axes_on_every_path() {
    let parse = |before: &[u32], source: &[u32]| {
        let mut words = vec![0xfffe0200];
        words.extend_from_slice(before);
        words.extend_from_slice(source);
        words.extend_from_slice(&[0x02000001, 0xd00f0000, 0xa0e40005, 0xffff]);
        Program::decode(Some(&words), None).and_then(|p| p.vertex)
    };
    let set = [0x0200002e, 0xb0020000, 0xa0550003];
    let fetch = [0x03000001, 0xc00f0000, 0xa0e42008, 0xb0550000];
    let valid = parse(&set, &fetch).unwrap();
    assert_eq!(valid.float_rows(), 256);
    assert_eq!(valid.constants, [3, 5]);
    assert!(valid.body.contains("addr9.y+8"));
    assert!(parse(&[], &fetch).is_none());
    assert!(parse(&set, &[0x02000001, fetch[1], fetch[2]]).is_none());
    for bad in [
        0xb0000000, 0xb0e40000, 0xb0550001, 0xb1550000, 0xb0552000, 0xa0550000,
    ] {
        assert!(parse(&set, &[fetch[0], fetch[1], fetch[2], bad]).is_none());
    }
    for bad in [0x80e42000, 0xa0e42100, 0xa0e40008] {
        assert!(parse(&set, &[fetch[0], fetch[1], bad, fetch[3]]).is_none());
    }
    let mut branch = vec![0x01000028, 0xe0e40801];
    branch.extend_from_slice(&set);
    branch.push(43);
    assert!(parse(&branch, &fetch).is_none());
    branch.pop();
    branch.push(42);
    branch.extend_from_slice(&set);
    branch.push(43);
    assert!(parse(&branch, &fetch).is_some());
}

#[test]
fn legacy_matrix_addressing_uses_implicit_x_and_preserves_local_constants() {
    let mut words = [
        0xfffe0101,
        81,
        0xa00f0009,
        0,
        1.0f32.to_bits(),
        0,
        0,
        1,
        0xb0010000,
        0xa0000000,
        20,
        0xc00f0000,
        0xa0e40001,
        0xa0e42008,
        1,
        0xd00f0000,
        0xa0e40009,
        0xffff,
    ];
    let stage = Program::decode(Some(&words), None).unwrap().vertex.unwrap();
    assert_eq!(stage.float_rows(), 256);
    assert_eq!(stage.overrides, [(9, [0., 1., 0., 0.])]);
    assert_eq!(stage.body.matches("read9(").count(), 4);
    assert!(stage.body.contains("addr9.x+11"));
    words[8] = 0xb0020000;
    assert!(Program::decode(Some(&words), None).is_none());
}
