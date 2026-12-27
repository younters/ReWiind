use crate::null::{Null, hash};
use crate::*;

#[test]
fn ids_reuse_slots_with_a_new_generation() {
    let mut ids = Ids::<Texture>::default();
    let a = ids.alloc();
    assert!(ids.valid(a));
    ids.release(a);
    assert!(!ids.valid(a));
    let b = ids.alloc();
    assert_eq!(a.index(), b.index());
    assert!(a != b && ids.valid(b));
    assert!(!ids.valid(Texture::NONE));
}

#[test]
fn records_decode_to_what_was_written() {
    let mut list = List::new();
    let t = Texture(5);
    let mut pass = PassDesc::load(t, Texture::NONE);
    pass.colour_start = Start::Clear;
    pass.clear_colour = [0.25, 0.5, 1.0, 0.0];
    pass.clear_depth = 0.75;
    pass.area = Rect {
        x: 4,
        y: 8,
        width: 16,
        height: 12,
    };
    let split_depth = DepthState {
        compare: CompareFunction::Equal,
        write: true,
    };
    let blit = Blit::new(
        t,
        Pipeline(14),
        &[Entry::texture(0, t, 0, 0), Entry::params(1)],
        &[9, 8, 7, 6],
    );
    list.texture(t, TextureDesc::new(64, 32, Roles::TARGET | Roles::ZEROED));
    list.pass(pass);
    list.bind(&[
        Entry::uniform(0, 1, 560),
        Entry::texture(1, t, 0, 1),
        Entry::sampler(9, Sampler(3)),
    ]);
    list.draw_split(
        30,
        9,
        true,
        &[
            (Pipeline(11), DepthState::default()),
            (Pipeline(12), split_depth),
        ],
    );
    list.end_pass();
    list.blit(&blit);
    assert!(validate(&list.words));
    let records: Vec<Record> = list.reader().collect();
    assert_eq!(records.len(), 6);
    assert!(matches!(records[0], Record::Texture(r) if r.desc.roles.contains(Roles::ZEROED)));
    assert_eq!(records[1], Record::Pass(pass));
    assert!(
        matches!(records[2], Record::Bind { count: 3, entries } if entries[2].kind == EntryKind::Sampler)
    );
    assert!(
        matches!(records[3], Record::DrawSplit(d) if d.passes == 2 && d.depth[1] == split_depth)
    );
    assert_eq!(records[5], Record::Blit(blit));
    assert!(!validate(&list.words[..list.words.len() - 1]));
}

#[test]
fn a_union_covers_both_rectangles_and_ignores_empty_ones() {
    let a = Rect {
        x: 10,
        y: 20,
        width: 30,
        height: 5,
    };
    let b = Rect::sized(4, 40);
    assert_eq!(a.union(b), Rect::sized(40, 40));
    assert_eq!(b.union(a), a.union(b));
    let empty = Rect {
        x: 500,
        y: 500,
        width: 0,
        height: 9,
    };
    assert_eq!(a.union(empty), a);
    assert_eq!(empty.union(a), a);
}

#[test]
#[should_panic(expected = "outside the pass's area")]
fn drawing_outside_a_pass_area_is_caught() {
    let mut list = List::new();
    list.pass(PassDesc {
        area: Rect::sized(128, 128),
        ..PassDesc::load(Texture(1), Texture::NONE)
    });
    list.scissor(Rect::sized(129, 128));
    list.end_pass();
    crate::null::hash(&list);
}

#[test]
fn the_null_hash_ignores_ids_and_ring_placement_but_not_bytes() {
    let record = |id_base: u32, padding: u32, value: u8| {
        let gfx = Null::new();
        let mut list = List::new();
        gfx.reserve(&mut list, Ring::Vertex, padding, 4);
        gfx.reserve(&mut list, Ring::Uniform, padding, 256);
        let vertices = gfx.reserve(&mut list, Ring::Vertex, 12, 4);
        gfx.span_mut(&mut list, vertices).fill(7);
        let uniforms = gfx.reserve(&mut list, Ring::Uniform, 16, 256);
        gfx.span_mut(&mut list, uniforms).fill(value);
        list.pass(PassDesc::load(Texture(id_base + 1), Texture::NONE));
        list.pipeline(Pipeline(id_base + 2), DepthState::default());
        list.bind(&[Entry::uniform(0, uniforms.chunk, 16)]);
        list.uniforms(uniforms.offset);
        list.geometry(vertices, 12, None, 0);
        list.draw(0, 3, false);
        list.end_pass();
        hash(&list)
    };
    assert_eq!(record(100, 0, 1), record(900, 40, 1));
    assert_ne!(record(100, 0, 1), record(100, 0, 2));
}

#[test]
fn the_reference_profile_turns_off_pixel_changing_capabilities() {
    let caps = Caps {
        sample_counts: 0b1111,
        early_fragment_tests: true,
        dual_source_blend: true,
        logic_op: true,
        separate_depth_state: true,
        ..Caps::default()
    };
    let reference = caps.effective(Profile::Reference);
    assert!(!reference.early_fragment_tests && !reference.separate_depth_state);
    assert_eq!(reference.sample_counts, 0b101);
    assert!(caps.effective(Profile::Native).early_fragment_tests);
    // The console's own operation, not a different picture.
    assert!(reference.logic_op);
}
