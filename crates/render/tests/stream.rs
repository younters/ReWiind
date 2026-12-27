#![cfg_attr(test, allow(clippy::unwrap_used))]

use alchemii_gx::{Decoder, Primitive, Vertex};
use alchemii_render::{
    Command, Draw, Frame, Image, Present, Range,
    stream::{Reader, Writer},
};
use std::{io::Cursor, sync::Arc};

#[test]
fn records_draw_references_float_bits_and_binary_frames() {
    let mut bytes = Vec::new();
    let mut writer = Writer::new(&mut bytes).unwrap();
    let mut draw = Command::Draw(Box::new(Draw {
        state: Decoder::new().state().clone(),
        primitive: Primitive::Points,
        vertices: vec![Vertex {
            position: [f32::from_bits(0x7fc0_1234), -0.0, 1.0],
            ..Default::default()
        }],
        colours: [[0; 4]; 4],
        constants: [[0; 4]; 4],
        copy_dependencies: Vec::new(),
        images: std::array::from_fn(|i| {
            (i == 0).then(|| {
                Arc::new(Image {
                    key_mip: None,
                    key_unavailable: false,
                    retained_mips: None,
                    id: 1,
                    size: [8, 4],
                    format: 1,
                    source: None,
                    levels: vec![vec![21; 32]].into(),
                    palette: None,
                })
            })
        }),
    }));
    writer.push(&mut draw).unwrap();
    writer.push(&mut draw).unwrap();
    let range = Range {
        address: 32,
        bytes: 4,
        generation: 5,
    };
    writer
        .push(&mut Command::Present(Present {
            frame: Frame {
                number: 3,
                time: 144,
                field_cycles: 879,
                width: 2,
                height: 1,
                even: false,
                interlaced: true,
                rgb: vec![1, 2, 10, 255, 0, 123],
            },
            stride: 32,
            range: Some(range),
            yuyv: None,
            bands: Vec::new(),
        }))
        .unwrap();
    writer.push(&mut Command::Reset).unwrap();
    writer.push(&mut draw).unwrap();
    writer.flush().unwrap();

    let mut reader = Reader::new(Cursor::new(bytes)).unwrap();
    let Some(Command::Draw(first)) = reader.read().unwrap() else {
        panic!("missing draw")
    };
    let Some(Command::Draw(second)) = reader.read().unwrap() else {
        panic!("missing second draw")
    };
    assert_eq!(
        first.vertices[0].position.map(f32::to_bits),
        [0x7fc0_1234, 0x8000_0000, 0x3f80_0000]
    );
    assert!(Arc::ptr_eq(
        first.images[0].as_ref().unwrap(),
        second.images[0].as_ref().unwrap()
    ));
    let Some(Command::Present(present)) = reader.read().unwrap() else {
        panic!("missing field")
    };
    assert_eq!(present.frame.rgb, [1, 2, 10, 255, 0, 123]);
    assert_eq!(present.range, Some(range));
    assert!(matches!(reader.read().unwrap(), Some(Command::Reset)));
    assert!(matches!(reader.read().unwrap(), Some(Command::Draw(_))));
    assert!(reader.read().unwrap().is_none());
}

#[test]
fn deferred_field_round_trips_binary_yuyv_and_keeps_record_boundaries() {
    let mut bytes = Vec::new();
    let mut writer = Writer::new(&mut bytes).unwrap();
    let stride = 32;
    let pixels = [235, 128, 16, 128, 10]
        .into_iter()
        .chain([0; 27])
        .chain([16, 128, 235, 128])
        .collect::<Vec<_>>();
    let mut present = Command::Present(Present {
        frame: Frame {
            number: 3,
            time: 144,
            field_cycles: 879,
            width: 2,
            height: 2,
            even: true,
            interlaced: true,
            rgb: Vec::new(),
        },
        stride,
        range: None,
        yuyv: Some(pixels.clone()),
        bands: Vec::new(),
    });
    writer.push(&mut present).unwrap();
    writer.push(&mut Command::Reset).unwrap();
    let Command::Present(original) = present else {
        panic!("writer changed the presentation command");
    };
    assert_eq!(original.yuyv.as_deref(), Some(pixels.as_slice()));

    let mut reader = Reader::new(Cursor::new(bytes)).unwrap();
    let Some(Command::Present(replayed)) = reader.read().unwrap() else {
        panic!("missing deferred field");
    };
    assert_eq!(replayed.stride, stride);
    assert!(replayed.frame.even && replayed.frame.interlaced && replayed.frame.rgb.is_empty());
    assert_eq!(replayed.yuyv.as_deref(), Some(pixels.as_slice()));
    assert!(matches!(reader.read().unwrap(), Some(Command::Reset)));
    assert!(reader.read().unwrap().is_none());
}
