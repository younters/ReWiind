#![allow(dead_code)]

use alchemii_gx::{Decoder, Memory, Primitive, Problem, Sink, State, Vertex};
use alchemii_transform::{Point, Shape, transform};

pub struct Null;

impl Memory for Null {
    fn read(&self, _address: u32, out: &mut [u8]) -> bool {
        out.fill(0);
        false
    }
}

impl Sink for Null {
    fn draw(&mut self, _state: &State, _primitive: Primitive, _vertices: &[Vertex]) {}
    fn bp_write(&mut self, _state: &State, _register: u8, _value: u32) {}
    fn display_list(&mut self, _address: u32, _length: u32) {}
    fn problem(&mut self, _problem: Problem) {}
}

pub struct Setup {
    decoder: Decoder,
}

impl Setup {
    pub fn new() -> Self {
        let mut setup = Self {
            decoder: Decoder::new(),
        };
        setup.xf(
            0,
            &[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        );
        setup.xf(0x1020, &[1.0, 0.0, 1.0, 0.0, 1.0, 0.0]);
        setup.raw_xf(0x1026, &[1]);
        setup.xf(0x101A, &[1.0, 1.0, 1.0, 0.0, 0.0, 0.0]);
        setup
    }

    pub fn raw_xf(&mut self, address: u16, values: &[u32]) {
        assert!(!values.is_empty() && values.len() <= 16);
        let mut command = vec![0x10, 0, values.len() as u8 - 1];
        command.extend_from_slice(&address.to_be_bytes());
        for value in values {
            command.extend_from_slice(&value.to_be_bytes());
        }
        self.decoder.feed(&command, &Null, &mut Null);
    }

    pub fn xf(&mut self, address: u16, values: &[f32]) {
        let values: Vec<u32> = values.iter().map(|value| value.to_bits()).collect();
        self.raw_xf(address, &values);
    }

    pub fn cp(&mut self, register: u8, value: u32) {
        let mut command = vec![0x08, register];
        command.extend_from_slice(&value.to_be_bytes());
        self.decoder.feed(&command, &Null, &mut Null);
    }

    pub fn bp(&mut self, register: u8, value: u32) {
        let mut command = vec![0x61, register];
        command.extend_from_slice(&value.to_be_bytes()[1..]);
        self.decoder.feed(&command, &Null, &mut Null);
    }

    pub fn state(&self) -> State {
        self.decoder.state().clone()
    }
}

pub fn vertex(x: f32, y: f32, z: f32) -> Vertex {
    Vertex {
        position: [x, y, z],
        ..Vertex::default()
    }
}

pub fn draw(state: &State, primitive: Primitive, vertices: &[Vertex]) -> Vec<Shape> {
    let mut out = Vec::new();
    transform(state, primitive, vertices, &mut out);
    out
}

pub fn triangle(state: &State, vertices: &[Vertex]) -> [Point; 3] {
    let shapes = draw(state, Primitive::Triangles, vertices);
    assert_eq!(shapes.len(), 1, "{shapes:?}");
    match shapes[0] {
        Shape::Triangle(points) => points,
        _ => unreachable!(),
    }
}

pub fn line(state: &State, vertices: &[Vertex]) -> [Point; 2] {
    let shapes = draw(state, Primitive::Lines, vertices);
    assert_eq!(shapes.len(), 1, "{shapes:?}");
    match shapes[0] {
        Shape::Line(points) => points,
        _ => unreachable!(),
    }
}

pub fn point(state: &State, vertex: Vertex) -> Point {
    let shapes = draw(state, Primitive::Points, &[vertex]);
    assert_eq!(shapes.len(), 1, "{shapes:?}");
    match shapes[0] {
        Shape::Point(point) => point,
        _ => unreachable!(),
    }
}

pub fn close(actual: f32, expected: f32) {
    let tolerance = 1e-3 * expected.abs().max(1.0);
    assert!(
        (actual - expected).abs() <= tolerance,
        "actual {actual}, expected {expected}"
    );
}

pub fn rgba(red: u8, green: u8, blue: u8, alpha: u8) -> u32 {
    u32::from_be_bytes([red, green, blue, alpha])
}

pub fn textured_vertex(x: f32, y: f32, z: f32, colour: [u8; 4], texture: [f32; 2]) -> Vertex {
    let mut vertex = vertex(x, y, z);
    vertex.colours[0] = colour;
    vertex.textures[0] = texture;
    vertex
}
