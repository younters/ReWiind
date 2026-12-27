//! A small SPIR-V 1.3 binary module builder for the shader generator.
//!
//! It allocates ids, deduplicates types and constants, keeps instructions in the sections the
//! SPIR-V layout requires, and encodes the words. Targets Vulkan 1.3 (SPIR-V 1.3) with the
//! Logical GLSL450 memory model.

pub(crate) type Id = u32;

pub(crate) const VERSION: u32 = 0x0001_0300; // SPIR-V 1.3
const GENERATOR: u32 = 0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StorageClass {
    UniformConstant = 0,
    Input = 1,
    Uniform = 2,
    Output = 3,
    Function = 7,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ExecutionModel {
    Vertex = 0,
    Fragment = 4,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ExecutionMode {
    OriginUpperLeft = 7,
    EarlyFragmentTests = 9,
    DepthReplacing = 12,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Capability {
    Shader = 1,
    SampleRateShading = 35,
    ImageQuery = 50,
    DerivativeControl = 51,
}

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Decoration {
    SpecId = 1,
    Block = 2,
    ArrayStride = 6,
    Builtin = 11,
    NoPerspective = 13,
    Flat = 14,
    Centroid = 16,
    Sample = 17,
    NonWritable = 24,
    Location = 30,
    Index = 32,
    Binding = 33,
    DescriptorSet = 34,
    Offset = 35,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BuiltIn {
    Position = 0,
    FragCoord = 15,
    SampleId = 18,
    FragDepth = 22,
    VertexIndex = 42,
}

#[allow(dead_code)]
pub(crate) mod op {
    pub const NAME: u16 = 5;
    pub const MEMBER_NAME: u16 = 6;
    pub const EXT_INST_IMPORT: u16 = 11;
    pub const EXT_INST: u16 = 12;
    pub const MEMORY_MODEL: u16 = 14;
    pub const ENTRY_POINT: u16 = 15;
    pub const EXECUTION_MODE: u16 = 16;
    pub const CAPABILITY: u16 = 17;
    pub const TYPE_VOID: u16 = 19;
    pub const TYPE_BOOL: u16 = 20;
    pub const TYPE_INT: u16 = 21;
    pub const TYPE_FLOAT: u16 = 22;
    pub const TYPE_VECTOR: u16 = 23;
    pub const TYPE_IMAGE: u16 = 25;
    pub const TYPE_SAMPLER: u16 = 26;
    pub const TYPE_SAMPLED_IMAGE: u16 = 27;
    pub const TYPE_ARRAY: u16 = 28;
    pub const TYPE_STRUCT: u16 = 30;
    pub const TYPE_POINTER: u16 = 32;
    pub const TYPE_FUNCTION: u16 = 33;
    pub const CONSTANT_TRUE: u16 = 41;
    pub const CONSTANT_FALSE: u16 = 42;
    pub const CONSTANT: u16 = 43;
    pub const CONSTANT_COMPOSITE: u16 = 44;
    pub const SPEC_CONSTANT_TRUE: u16 = 48;
    pub const SPEC_CONSTANT_FALSE: u16 = 49;
    pub const SPEC_CONSTANT: u16 = 50;
    pub const FUNCTION: u16 = 54;
    pub const FUNCTION_PARAMETER: u16 = 55;
    pub const FUNCTION_END: u16 = 56;
    pub const FUNCTION_CALL: u16 = 57;
    pub const VARIABLE: u16 = 59;
    pub const LOAD: u16 = 61;
    pub const STORE: u16 = 62;
    pub const ACCESS_CHAIN: u16 = 65;
    pub const DECORATE: u16 = 71;
    pub const MEMBER_DECORATE: u16 = 72;
    pub const VECTOR_EXTRACT_DYNAMIC: u16 = 77;
    pub const VECTOR_SHUFFLE: u16 = 79;
    pub const COMPOSITE_CONSTRUCT: u16 = 80;
    pub const COMPOSITE_EXTRACT: u16 = 81;
    pub const COMPOSITE_INSERT: u16 = 82;
    pub const COPY_OBJECT: u16 = 83;
    pub const SAMPLED_IMAGE: u16 = 86;
    pub const IMAGE_SAMPLE_IMPLICIT_LOD: u16 = 87;
    pub const IMAGE_SAMPLE_EXPLICIT_LOD: u16 = 88;
    pub const IMAGE_FETCH: u16 = 95;
    pub const IMAGE_GATHER: u16 = 96;
    pub const IMAGE_QUERY_SIZE_LOD: u16 = 103;
    pub const IMAGE_QUERY_SIZE: u16 = 104;
    pub const IMAGE_QUERY_LEVELS: u16 = 106;
    pub const IMAGE_QUERY_SAMPLES: u16 = 107;
    pub const CONVERT_F_TO_U: u16 = 109;
    pub const CONVERT_F_TO_S: u16 = 110;
    pub const CONVERT_S_TO_F: u16 = 111;
    pub const CONVERT_U_TO_F: u16 = 112;
    pub const BITCAST: u16 = 124;
    pub const S_NEGATE: u16 = 126;
    pub const F_NEGATE: u16 = 127;
    pub const I_ADD: u16 = 128;
    pub const F_ADD: u16 = 129;
    pub const I_SUB: u16 = 130;
    pub const F_SUB: u16 = 131;
    pub const I_MUL: u16 = 132;
    pub const F_MUL: u16 = 133;
    pub const U_DIV: u16 = 134;
    pub const S_DIV: u16 = 135;
    pub const F_DIV: u16 = 136;
    pub const U_MOD: u16 = 137;
    pub const S_REM: u16 = 138;
    pub const S_MOD: u16 = 139;
    pub const VECTOR_TIMES_SCALAR: u16 = 142;
    pub const DOT: u16 = 148;
    pub const LOGICAL_EQUAL: u16 = 164;
    pub const LOGICAL_NOT_EQUAL: u16 = 165;
    pub const LOGICAL_OR: u16 = 166;
    pub const LOGICAL_AND: u16 = 167;
    pub const LOGICAL_NOT: u16 = 168;
    pub const SELECT: u16 = 169;
    pub const I_EQUAL: u16 = 170;
    pub const I_NOT_EQUAL: u16 = 171;
    pub const U_GREATER_THAN: u16 = 172;
    pub const S_GREATER_THAN: u16 = 173;
    pub const U_GREATER_THAN_EQUAL: u16 = 174;
    pub const S_GREATER_THAN_EQUAL: u16 = 175;
    pub const U_LESS_THAN: u16 = 176;
    pub const S_LESS_THAN: u16 = 177;
    pub const U_LESS_THAN_EQUAL: u16 = 178;
    pub const S_LESS_THAN_EQUAL: u16 = 179;
    pub const F_ORD_EQUAL: u16 = 180;
    pub const F_ORD_NOT_EQUAL: u16 = 182;
    pub const F_UNORD_NOT_EQUAL: u16 = 183;
    pub const F_ORD_LESS_THAN: u16 = 184;
    pub const F_ORD_GREATER_THAN: u16 = 186;
    pub const F_ORD_LESS_THAN_EQUAL: u16 = 188;
    pub const F_ORD_GREATER_THAN_EQUAL: u16 = 190;
    pub const SHIFT_RIGHT_LOGICAL: u16 = 194;
    pub const SHIFT_RIGHT_ARITHMETIC: u16 = 195;
    pub const SHIFT_LEFT_LOGICAL: u16 = 196;
    pub const BITWISE_OR: u16 = 197;
    pub const BITWISE_XOR: u16 = 198;
    pub const BITWISE_AND: u16 = 199;
    pub const NOT: u16 = 200;
    pub const DP_DX_COARSE: u16 = 213;
    pub const DP_DY_COARSE: u16 = 214;
    pub const LOOP_MERGE: u16 = 246;
    pub const SELECTION_MERGE: u16 = 247;
    pub const LABEL: u16 = 248;
    pub const BRANCH: u16 = 249;
    pub const BRANCH_CONDITIONAL: u16 = 250;
    pub const SWITCH: u16 = 251;
    pub const KILL: u16 = 252;
    pub const RETURN: u16 = 253;
    pub const RETURN_VALUE: u16 = 254;
    pub const UNREACHABLE: u16 = 255;
}

/// GLSL.std.450 extended instruction numbers.
pub(crate) mod glsl {
    pub const ROUND_EVEN: u32 = 2;
    pub const F_ABS: u32 = 4;
    pub const FLOOR: u32 = 8;
    pub const CEIL: u32 = 9;
    pub const POW: u32 = 26;
    pub const EXP2: u32 = 29;
    pub const SQRT: u32 = 31;
    pub const F_MIN: u32 = 37;
    pub const U_MIN: u32 = 38;
    pub const S_MIN: u32 = 39;
    pub const F_MAX: u32 = 40;
    pub const U_MAX: u32 = 41;
    pub const S_MAX: u32 = 42;
    pub const F_CLAMP: u32 = 43;
    pub const U_CLAMP: u32 = 44;
    pub const S_CLAMP: u32 = 45;
    pub const LENGTH: u32 = 66;
    pub const NORMALIZE: u32 = 69;
    pub const FIND_U_MSB: u32 = 75;
}

#[derive(Clone, PartialEq, Eq)]
enum TypeKey {
    Void,
    Boolean,
    IntSigned,
    IntUnsigned,
    Float,
    Vector {
        component: Id,
        count: u32,
    },
    Image {
        scalar: Id,
        multisampled: bool,
    },
    Sampler,
    SampledImage(Id),
    Array {
        element: Id,
        length: Id,
        stride: u32,
    },
    Pointer {
        storage: StorageClass,
        pointee: Id,
    },
    Function {
        result: Id,
        params: Vec<Id>,
    },
    Struct(Vec<Id>),
}

#[derive(Clone)]
struct TypeRec {
    id: Id,
    key: TypeKey,
}

#[derive(Clone, PartialEq, Eq)]
enum ConstKind {
    Bool(bool),
    Bits(u32),
    Composite(Vec<Id>),
}

#[derive(Clone)]
struct ConstRec {
    id: Id,
    ty: Id,
    kind: ConstKind,
}

#[derive(Clone, Copy)]
pub(crate) struct Param {
    pub ty: Id,
    pub id: Id,
}

#[derive(Clone, Copy)]
struct VarDecl {
    pointer_ty: Id,
    id: Id,
}

#[derive(Clone)]
pub(crate) struct Block {
    pub label: Id,
    words: Vec<u32>,
}

#[derive(Clone, Copy)]
struct IfFrame {
    merge: Id,
    else_label: Id,
    else_created: bool,
    chain_close: usize,
}

#[derive(Clone, Default)]
pub(crate) struct Function {
    pub id: Id,
    pub return_type: Id,
    pub function_type: Id,
    pub params: Vec<Param>,
    variables: Vec<VarDecl>,
    pub blocks: Vec<Block>,
    pub current: usize,
    pub terminated: bool,
    if_stack: Vec<IfFrame>,
}

pub(crate) struct SwitchPair {
    pub value: u32,
    pub label: Id,
}

#[allow(dead_code)]
impl Function {
    pub fn emit(&mut self, opcode: u16, operands: &[u32]) {
        emit_words(&mut self.blocks[self.current].words, opcode, operands);
    }

    pub fn append_block(&mut self, label: Id) -> usize {
        self.blocks.push(Block {
            label,
            words: Vec::new(),
        });
        self.blocks.len() - 1
    }

    /// Appends a new block and keeps building in it.
    pub fn start_block(&mut self, label: Id) {
        self.current = self.append_block(label);
        self.terminated = false;
    }

    pub fn branch(&mut self, target: Id) {
        self.emit(op::BRANCH, &[target]);
        self.terminated = true;
    }

    pub fn branch_conditional(&mut self, condition: Id, true_target: Id, false_target: Id) {
        self.emit(
            op::BRANCH_CONDITIONAL,
            &[condition, true_target, false_target],
        );
        self.terminated = true;
    }

    pub fn selection_merge(&mut self, merge: Id) {
        self.emit(op::SELECTION_MERGE, &[merge, 0]);
    }

    pub fn loop_merge(&mut self, merge: Id, continue_target: Id) {
        self.emit(op::LOOP_MERGE, &[merge, continue_target, 0]);
    }

    pub fn switch_selector(&mut self, selector: Id, default: Id, pairs: &[SwitchPair]) {
        let mut ops = Vec::with_capacity(2 + pairs.len() * 2);
        ops.push(selector);
        ops.push(default);
        for pair in pairs {
            ops.push(pair.value);
            ops.push(pair.label);
        }
        self.emit(op::SWITCH, &ops);
        self.terminated = true;
    }

    pub fn kill(&mut self) {
        self.emit(op::KILL, &[]);
        self.terminated = true;
    }

    pub fn return_void(&mut self) {
        self.emit(op::RETURN, &[]);
        self.terminated = true;
    }

    pub fn return_value(&mut self, value: Id) {
        self.emit(op::RETURN_VALUE, &[value]);
        self.terminated = true;
    }

    /// Begins a structured `if`. The else block is materialised when else_start or
    /// else_if_start is used, or left empty by end_if otherwise.
    pub fn if_start(&mut self, module: &mut Module, condition: Id) {
        let merge = module.new_id();
        let then_label = module.new_id();
        let else_label = module.new_id();
        self.selection_merge(merge);
        self.branch_conditional(condition, then_label, else_label);
        self.if_stack.push(IfFrame {
            merge,
            else_label,
            else_created: false,
            chain_close: 0,
        });
        self.start_block(then_label);
    }

    /// Ends the current branch of an if chain and starts the block where the next
    /// condition is computed. The condition itself is supplied to `else_if_cond`.
    pub fn else_if_start(&mut self, _module: &mut Module) {
        let top = self.if_stack.last().copied().expect("if stack frame");
        if !self.terminated {
            self.branch(top.merge);
        }
        self.start_block(top.else_label);
    }

    /// Emits the condition of an `else if` in the block opened by `else_if_start`, then
    /// enters its then block. The else-if is a nested selection whose merge flows to
    /// the enclosing chain's merge block once the chain ends.
    pub fn else_if_cond(&mut self, module: &mut Module, condition: Id) {
        let chain_close = self.if_stack.last().expect("if stack frame").chain_close + 1;
        let merge = module.new_id();
        let then_label = module.new_id();
        let else_label = module.new_id();
        self.selection_merge(merge);
        self.branch_conditional(condition, then_label, else_label);
        self.if_stack.push(IfFrame {
            merge,
            else_label,
            else_created: false,
            chain_close,
        });
        self.start_block(then_label);
    }

    pub fn else_start(&mut self) {
        let top = self.if_stack.last().copied().expect("if stack frame");
        if !self.terminated {
            self.branch(top.merge);
        }
        self.start_block(top.else_label);
        self.if_stack
            .last_mut()
            .expect("if stack frame")
            .else_created = true;
    }

    pub fn end_if(&mut self) {
        let inner = self.if_stack.pop().expect("if stack frame");
        if !self.terminated {
            self.branch(inner.merge);
        }
        if !inner.else_created {
            self.start_block(inner.else_label);
            self.branch(inner.merge);
        }
        self.start_block(inner.merge);
        let mut remaining = inner.chain_close;
        while remaining > 0 {
            remaining -= 1;
            let outer = self.if_stack.pop().expect("if stack frame");
            self.branch(outer.merge);
            self.start_block(outer.merge);
        }
    }

    pub fn function_variable(&mut self, module: &mut Module, ty: Id) -> Id {
        let pointer_ty = module.type_pointer(StorageClass::Function, ty);
        let id = module.new_id();
        self.variables.push(VarDecl { pointer_ty, id });
        id
    }
}

pub(crate) struct Module {
    next_id: Id,
    capabilities: Vec<u32>,
    ext_imports: Vec<u32>,
    entry_points: Vec<u32>,
    execution_modes: Vec<u32>,
    debug: Vec<u32>,
    annotations: Vec<u32>,
    declarations: Vec<u32>,
    functions: Vec<u32>,
    open_functions: Vec<Function>,
    type_recs: Vec<TypeRec>,
    const_recs: Vec<ConstRec>,
    glsl: Id,
    boolean: Id,
    signed32: Id,
    unsigned32: Id,
    float32: Id,
    void_type: Id,
}

#[allow(dead_code)]
impl Module {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            capabilities: Vec::new(),
            ext_imports: Vec::new(),
            entry_points: Vec::new(),
            execution_modes: Vec::new(),
            debug: Vec::new(),
            annotations: Vec::new(),
            declarations: Vec::new(),
            functions: Vec::new(),
            open_functions: Vec::new(),
            type_recs: Vec::new(),
            const_recs: Vec::new(),
            glsl: 0,
            boolean: 0,
            signed32: 0,
            unsigned32: 0,
            float32: 0,
            void_type: 0,
        }
    }

    pub fn new_id(&mut self) -> Id {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn add_capability(&mut self, capability: Capability) {
        let value = capability as u32;
        let mut i = 0;
        while i < self.capabilities.len() {
            let header = self.capabilities[i];
            if header & 0xffff == op::CAPABILITY as u32 && self.capabilities[i + 1] == value {
                return;
            }
            i += (header >> 16) as usize;
        }
        emit_words(&mut self.capabilities, op::CAPABILITY, &[value]);
    }

    pub fn add_execution_mode(&mut self, function: Id, mode: ExecutionMode) {
        emit_words(
            &mut self.execution_modes,
            op::EXECUTION_MODE,
            &[function, mode as u32],
        );
    }

    pub fn add_entry_point(
        &mut self,
        model: ExecutionModel,
        function: Id,
        entry_name: &str,
        interfaces: &[Id],
    ) {
        let mut words = Vec::new();
        words.push(model as u32);
        words.push(function);
        append_string(&mut words, entry_name);
        words.extend_from_slice(interfaces);
        emit_words(&mut self.entry_points, op::ENTRY_POINT, &words);
    }

    pub fn name(&mut self, target: Id, text: &str) {
        let mut words = vec![target];
        append_string(&mut words, text);
        emit_words(&mut self.debug, op::NAME, &words);
    }

    pub fn member_name(&mut self, structure: Id, member: u32, text: &str) {
        let mut words = vec![structure, member];
        append_string(&mut words, text);
        emit_words(&mut self.debug, op::MEMBER_NAME, &words);
    }

    pub fn decorate(&mut self, target: Id, decoration: Decoration, literals: &[u32]) {
        let mut ops = vec![target, decoration as u32];
        ops.extend_from_slice(literals);
        emit_words(&mut self.annotations, op::DECORATE, &ops);
    }

    pub fn member_decorate(
        &mut self,
        structure: Id,
        member: u32,
        decoration: Decoration,
        literals: &[u32],
    ) {
        let mut ops = vec![structure, member, decoration as u32];
        ops.extend_from_slice(literals);
        emit_words(&mut self.annotations, op::MEMBER_DECORATE, &ops);
    }

    fn find_type(&self, key: &TypeKey) -> Option<Id> {
        self.type_recs
            .iter()
            .find(|rec| &rec.key == key)
            .map(|rec| rec.id)
    }

    pub fn type_void(&mut self) -> Id {
        if self.void_type != 0 {
            return self.void_type;
        }
        if let Some(id) = self.find_type(&TypeKey::Void) {
            self.void_type = id;
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec {
            id,
            key: TypeKey::Void,
        });
        emit_words(&mut self.declarations, op::TYPE_VOID, &[id]);
        self.void_type = id;
        id
    }

    pub fn type_bool(&mut self) -> Id {
        if self.boolean != 0 {
            return self.boolean;
        }
        if let Some(id) = self.find_type(&TypeKey::Boolean) {
            self.boolean = id;
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec {
            id,
            key: TypeKey::Boolean,
        });
        emit_words(&mut self.declarations, op::TYPE_BOOL, &[id]);
        self.boolean = id;
        id
    }

    pub fn type_int(&mut self, signed: bool) -> Id {
        if signed && self.signed32 != 0 {
            return self.signed32;
        }
        if !signed && self.unsigned32 != 0 {
            return self.unsigned32;
        }
        let key = if signed {
            TypeKey::IntSigned
        } else {
            TypeKey::IntUnsigned
        };
        if let Some(id) = self.find_type(&key) {
            if signed {
                self.signed32 = id;
            } else {
                self.unsigned32 = id;
            }
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec { id, key });
        emit_words(
            &mut self.declarations,
            op::TYPE_INT,
            &[id, 32, u32::from(signed)],
        );
        if signed {
            self.signed32 = id;
        } else {
            self.unsigned32 = id;
        }
        id
    }

    pub fn type_float(&mut self) -> Id {
        if self.float32 != 0 {
            return self.float32;
        }
        if let Some(id) = self.find_type(&TypeKey::Float) {
            self.float32 = id;
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec {
            id,
            key: TypeKey::Float,
        });
        emit_words(&mut self.declarations, op::TYPE_FLOAT, &[id, 32]);
        self.float32 = id;
        id
    }

    pub fn type_vector(&mut self, component: Id, count: u32) -> Id {
        let key = TypeKey::Vector { component, count };
        if let Some(id) = self.find_type(&key) {
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec { id, key });
        emit_words(
            &mut self.declarations,
            op::TYPE_VECTOR,
            &[id, component, count],
        );
        id
    }

    pub fn type_image(&mut self, sampled_type: Id) -> Id {
        self.type_image_2d(sampled_type, false)
    }

    pub fn type_image_2d(&mut self, sampled_type: Id, multisampled: bool) -> Id {
        let key = TypeKey::Image {
            scalar: sampled_type,
            multisampled,
        };
        if let Some(id) = self.find_type(&key) {
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec { id, key });
        // 2D, not depth, not arrayed, sampled=1, Unknown format.
        emit_words(
            &mut self.declarations,
            op::TYPE_IMAGE,
            &[id, sampled_type, 1, 0, 0, u32::from(multisampled), 1, 0],
        );
        id
    }

    pub fn type_sampler(&mut self) -> Id {
        if let Some(id) = self.find_type(&TypeKey::Sampler) {
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec {
            id,
            key: TypeKey::Sampler,
        });
        emit_words(&mut self.declarations, op::TYPE_SAMPLER, &[id]);
        id
    }

    pub fn type_sampled_image(&mut self, image: Id) -> Id {
        let key = TypeKey::SampledImage(image);
        if let Some(id) = self.find_type(&key) {
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec { id, key });
        emit_words(&mut self.declarations, op::TYPE_SAMPLED_IMAGE, &[id, image]);
        id
    }

    /// A zero stride leaves local arrays without an explicit memory layout.
    pub fn type_array(&mut self, element: Id, length: Id, stride: u32) -> Id {
        let key = TypeKey::Array {
            element,
            length,
            stride,
        };
        if let Some(id) = self.find_type(&key) {
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec { id, key });
        emit_words(
            &mut self.declarations,
            op::TYPE_ARRAY,
            &[id, element, length],
        );
        if stride != 0 {
            self.decorate(id, Decoration::ArrayStride, &[stride]);
        }
        id
    }

    pub fn type_pointer(&mut self, storage: StorageClass, pointee: Id) -> Id {
        let key = TypeKey::Pointer { storage, pointee };
        if let Some(id) = self.find_type(&key) {
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec { id, key });
        emit_words(
            &mut self.declarations,
            op::TYPE_POINTER,
            &[id, storage as u32, pointee],
        );
        id
    }

    pub fn type_struct(&mut self, members: &[Id]) -> Id {
        let key = TypeKey::Struct(members.to_vec());
        if let Some(id) = self.find_type(&key) {
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec { id, key });
        let mut ops = vec![id];
        ops.extend_from_slice(members);
        emit_words(&mut self.declarations, op::TYPE_STRUCT, &ops);
        id
    }

    pub fn type_function(&mut self, result: Id, params: &[Id]) -> Id {
        let key = TypeKey::Function {
            result,
            params: params.to_vec(),
        };
        if let Some(id) = self.find_type(&key) {
            return id;
        }
        let id = self.new_id();
        self.type_recs.push(TypeRec { id, key });
        let mut ops = vec![id, result];
        ops.extend_from_slice(params);
        emit_words(&mut self.declarations, op::TYPE_FUNCTION, &ops);
        id
    }

    fn find_constant(&self, ty: Id, kind: &ConstKind) -> Option<Id> {
        self.const_recs
            .iter()
            .find(|rec| rec.ty == ty && &rec.kind == kind)
            .map(|rec| rec.id)
    }

    /// Named specialization constants are distinct even when defaults coincide.
    pub fn specialization_u32(&mut self, index: u32, label: &str, default: u32) -> Id {
        let id = self.new_id();
        let unsigned = self.type_int(false);
        emit_words(
            &mut self.declarations,
            op::SPEC_CONSTANT,
            &[unsigned, id, default],
        );
        self.name(id, label);
        self.decorate(id, Decoration::SpecId, &[index]);
        id
    }

    pub fn specialization_bool(&mut self, index: u32, label: &str, default: bool) -> Id {
        let id = self.new_id();
        let boolean = self.type_bool();
        let opcode = if default {
            op::SPEC_CONSTANT_TRUE
        } else {
            op::SPEC_CONSTANT_FALSE
        };
        emit_words(&mut self.declarations, opcode, &[boolean, id]);
        self.name(id, label);
        self.decorate(id, Decoration::SpecId, &[index]);
        id
    }

    pub fn constant_bool(&mut self, value: bool) -> Id {
        let ty = self.type_bool();
        let kind = ConstKind::Bool(value);
        if let Some(id) = self.find_constant(ty, &kind) {
            return id;
        }
        let id = self.new_id();
        self.const_recs.push(ConstRec { id, ty, kind });
        let opcode = if value {
            op::CONSTANT_TRUE
        } else {
            op::CONSTANT_FALSE
        };
        emit_words(&mut self.declarations, opcode, &[ty, id]);
        id
    }

    pub fn constant_bits(&mut self, ty: Id, bits: u32) -> Id {
        let kind = ConstKind::Bits(bits);
        if let Some(id) = self.find_constant(ty, &kind) {
            return id;
        }
        let id = self.new_id();
        self.const_recs.push(ConstRec { id, ty, kind });
        emit_words(&mut self.declarations, op::CONSTANT, &[ty, id, bits]);
        id
    }

    pub fn constant_i32(&mut self, value: i32) -> Id {
        let ty = self.type_int(true);
        self.constant_bits(ty, value as u32)
    }

    pub fn constant_u32(&mut self, value: u32) -> Id {
        let ty = self.type_int(false);
        self.constant_bits(ty, value)
    }

    pub fn constant_f32_bits(&mut self, bits: u32) -> Id {
        let ty = self.type_float();
        self.constant_bits(ty, bits)
    }

    pub fn constant_f32(&mut self, value: f32) -> Id {
        self.constant_f32_bits(value.to_bits())
    }

    pub fn constant_composite(&mut self, ty: Id, parts: &[Id]) -> Id {
        let kind = ConstKind::Composite(parts.to_vec());
        if let Some(id) = self.find_constant(ty, &kind) {
            return id;
        }
        let id = self.new_id();
        self.const_recs.push(ConstRec { id, ty, kind });
        let mut ops = vec![ty, id];
        ops.extend_from_slice(parts);
        emit_words(&mut self.declarations, op::CONSTANT_COMPOSITE, &ops);
        id
    }

    pub fn glsl_ext(&mut self) -> Id {
        if self.glsl != 0 {
            return self.glsl;
        }
        let id = self.new_id();
        let mut words = vec![id];
        append_string(&mut words, "GLSL.std.450");
        emit_words(&mut self.ext_imports, op::EXT_INST_IMPORT, &words);
        self.glsl = id;
        id
    }

    pub fn global_variable(&mut self, storage: StorageClass, pointee: Id) -> Id {
        let pointer_ty = self.type_pointer(storage, pointee);
        let id = self.new_id();
        emit_words(
            &mut self.declarations,
            op::VARIABLE,
            &[pointer_ty, id, storage as u32],
        );
        id
    }

    pub fn create_function(&mut self, result: Id, param_types: &[Id]) -> usize {
        let function_ty = self.type_function(result, param_types);
        let id = self.new_id();
        let mut params = Vec::with_capacity(param_types.len());
        for &ty in param_types {
            params.push(Param {
                ty,
                id: self.new_id(),
            });
        }
        let entry = self.new_id();
        let mut function = Function {
            id,
            return_type: result,
            function_type: function_ty,
            params,
            variables: Vec::new(),
            blocks: Vec::new(),
            current: 0,
            terminated: false,
            if_stack: Vec::new(),
        };
        function.append_block(entry);
        function.current = 0;
        self.open_functions.push(function);
        self.open_functions.len() - 1
    }

    pub fn function(&self, index: usize) -> &Function {
        &self.open_functions[index]
    }

    pub fn function_mut(&mut self, index: usize) -> &mut Function {
        &mut self.open_functions[index]
    }

    pub fn finish_function(&mut self, index: usize) {
        let function = std::mem::take(&mut self.open_functions[index]);
        emit_words(
            &mut self.functions,
            op::FUNCTION,
            &[function.return_type, function.id, 0, function.function_type],
        );
        for param in &function.params {
            emit_words(
                &mut self.functions,
                op::FUNCTION_PARAMETER,
                &[param.ty, param.id],
            );
        }
        for (block_index, block) in function.blocks.iter().enumerate() {
            emit_words(&mut self.functions, op::LABEL, &[block.label]);
            if block_index == 0 {
                for variable in &function.variables {
                    emit_words(
                        &mut self.functions,
                        op::VARIABLE,
                        &[
                            variable.pointer_ty,
                            variable.id,
                            StorageClass::Function as u32,
                        ],
                    );
                }
            }
            self.functions.extend_from_slice(&block.words);
        }
        emit_words(&mut self.functions, op::FUNCTION_END, &[]);
    }

    pub fn fn_function_variable(&mut self, fi: usize, ty: Id) -> Id {
        let pointer_ty = self.type_pointer(StorageClass::Function, ty);
        let id = self.new_id();
        self.function_mut(fi)
            .variables
            .push(VarDecl { pointer_ty, id });
        id
    }

    pub fn fn_if_start(&mut self, fi: usize, condition: Id) {
        let merge = self.new_id();
        let then_label = self.new_id();
        let else_label = self.new_id();
        let f = self.function_mut(fi);
        f.selection_merge(merge);
        f.branch_conditional(condition, then_label, else_label);
        f.if_stack.push(IfFrame {
            merge,
            else_label,
            else_created: false,
            chain_close: 0,
        });
        f.start_block(then_label);
    }

    pub fn fn_else_if_start(&mut self, fi: usize) {
        let f = self.function_mut(fi);
        let top = f.if_stack.last().copied().expect("if stack frame");
        if !f.terminated {
            f.branch(top.merge);
        }
        f.start_block(top.else_label);
    }

    pub fn fn_else_if_cond(&mut self, fi: usize, condition: Id) {
        let chain_close = self
            .function(fi)
            .if_stack
            .last()
            .expect("if stack frame")
            .chain_close
            + 1;
        let merge = self.new_id();
        let then_label = self.new_id();
        let else_label = self.new_id();
        let f = self.function_mut(fi);
        f.selection_merge(merge);
        f.branch_conditional(condition, then_label, else_label);
        f.if_stack.push(IfFrame {
            merge,
            else_label,
            else_created: false,
            chain_close,
        });
        f.start_block(then_label);
    }

    pub fn fn_else_start(&mut self, fi: usize) {
        let f = self.function_mut(fi);
        f.else_start();
    }

    pub fn fn_end_if(&mut self, fi: usize) {
        let f = self.function_mut(fi);
        f.end_if();
    }

    pub fn finish(self) -> Vec<u32> {
        let mut out = vec![0x0723_0203, VERSION, GENERATOR, self.next_id, 0];
        out.extend_from_slice(&self.capabilities);
        out.extend_from_slice(&self.ext_imports);
        emit_words(&mut out, op::MEMORY_MODEL, &[0, 1]); // Logical, GLSL450
        out.extend_from_slice(&self.entry_points);
        out.extend_from_slice(&self.execution_modes);
        out.extend_from_slice(&self.debug);
        out.extend_from_slice(&self.annotations);
        out.extend_from_slice(&self.declarations);
        out.extend_from_slice(&self.functions);
        out
    }
}

fn emit_words(list: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
    list.push(((operands.len() as u32 + 1) << 16) | u32::from(opcode));
    list.extend_from_slice(operands);
}

fn append_string(words: &mut Vec<u32>, text: &str) {
    let bytes = text.as_bytes();
    let mut index = 0;
    loop {
        let mut word = 0u32;
        for byte in 0..4 {
            let position = index + byte;
            if position < bytes.len() {
                word |= u32::from(bytes[position]) << (8 * byte);
            }
        }
        words.push(word);
        if index + 4 > bytes.len() {
            break;
        }
        index += 4;
    }
}

// ---------------------------------------------------------------------------
// SPIR-V emitter and module assembly.
// ---------------------------------------------------------------------------

use crate::NativeFeatures;
use crate::emit::{
    Emit, Kind, LoopToken, ModuleOptions, Ty, UniformField, UtilityDefault, Val, Var, VertexInputs,
    emit_fragment_body, ty, used_maps_and_coords, vertex_inputs, writes_frag_depth,
};
use crate::key::Key;
use crate::utility::{CopyOverrides, Utility, UtilityInputs, utility_body, utility_vertex};

struct SpvContext {
    module: Module,
    general: bool,
    uniform_var: Id,
    uniform_struct: Id,
    image_ty: Id,
    ms_image_ty: Id,
    sampler_ty: Id,
    sampled_image_ty: Id,
    map_image: [Id; 8],
    map_sampler: [Id; 8],
    min_sampler: [Id; 8],
    lod16: Id,
    lod_sample: [[Id; 8]; 2],
    replacement_image: [Id; 8],
    vertex_in_position: Id,
    vertex_in_raster: [Id; 2],
    vertex_in_stq: [Id; 8],
    vertex_out_position: Id,
    vertex_out_raster: [Id; 2],
    vertex_out_stq: [Id; 8],
    vertex_out_sample_depth: Id,
    frag_in_position: Id,
    frag_in_raster: [Id; 2],
    frag_in_stq: [Id; 8],
    frag_in_sample_depth: Id,
    frag_out_colour: Id,
    frag_secondary: Id,
    logic_op: u8,
    logic_image: Id,
    logic_sample: Id,
    frag_out_depth: Id,
    float_to_int: [Id; 5],
    sample_direct: [Id; 8],
    anisotropic: [Id; 16],
    anisotropic_maps: u8,
    anisotropy: u8,
    gen_coordinate: Id,
    gen_wrap_axis: Id,
    gen_swizzle: Id,
    gen_konst: Id,
    gen_constant_colour: Id,
    gen_alpha_compare: Id,
    gen_combine: Id,
    gen_stage_coord: Id,
    gen_fogged: Id,
    gen_lookup: Id,
    gen_shade: Id,
    gen_coord_ty: Id,
    gen_fragment_ty: Id,
}

impl SpvContext {
    fn new() -> Self {
        Self {
            module: Module::new(),
            general: false,
            uniform_var: 0,
            uniform_struct: 0,
            image_ty: 0,
            ms_image_ty: 0,
            sampler_ty: 0,
            sampled_image_ty: 0,
            map_image: [0; 8],
            map_sampler: [0; 8],
            min_sampler: [0; 8],
            lod16: 0,
            lod_sample: [[0; 8]; 2],
            replacement_image: [0; 8],
            vertex_in_position: 0,
            vertex_in_raster: [0; 2],
            vertex_in_stq: [0; 8],
            vertex_out_position: 0,
            vertex_out_raster: [0; 2],
            vertex_out_stq: [0; 8],
            vertex_out_sample_depth: 0,
            frag_in_position: 0,
            frag_in_raster: [0; 2],
            frag_in_stq: [0; 8],
            frag_in_sample_depth: 0,
            frag_out_colour: 0,
            frag_secondary: 0,
            logic_op: 0,
            logic_image: 0,
            logic_sample: 0,
            frag_out_depth: 0,
            float_to_int: [0; 5],
            sample_direct: [0; 8],
            anisotropic: [0; 16],
            anisotropic_maps: 0,
            anisotropy: 1,
            gen_coordinate: 0,
            gen_wrap_axis: 0,
            gen_swizzle: 0,
            gen_konst: 0,
            gen_constant_colour: 0,
            gen_alpha_compare: 0,
            gen_combine: 0,
            gen_stage_coord: 0,
            gen_fogged: 0,
            gen_lookup: 0,
            gen_shade: 0,
            gen_coord_ty: 0,
            gen_fragment_ty: 0,
        }
    }
}

fn spv_scalar_type(module: &mut Module, scalar: Kind) -> Id {
    match scalar {
        Kind::Boolean => module.type_bool(),
        Kind::I32 => module.type_int(true),
        Kind::U32 => module.type_int(false),
        Kind::F32 => module.type_float(),
    }
}

fn spv_type_id(module: &mut Module, t: Ty) -> Id {
    let scalar = spv_scalar_type(module, t.scalar);
    if t.width == 1 {
        scalar
    } else {
        module.type_vector(scalar, u32::from(t.width))
    }
}

fn mk(t: Ty, id: Id) -> Val {
    Val {
        ty: t,
        text: String::new(),
        id,
    }
}

struct SpirvEmitter<'a> {
    ctx: &'a mut SpvContext,
    func: usize,
}

#[derive(Clone, Copy)]
struct BinOperands {
    scalar: Kind,
    width: u8,
    a: Id,
    b: Id,
}

impl<'a> SpirvEmitter<'a> {
    fn type_id(&mut self, t: Ty) -> Id {
        spv_type_id(&mut self.ctx.module, t)
    }

    fn emit_result(&mut self, opcode: u16, result_type: Id, operands: &[u32]) -> Id {
        let id = self.ctx.module.new_id();
        let mut words = Vec::with_capacity(operands.len() + 2);
        words.push(result_type);
        words.push(id);
        words.extend_from_slice(operands);
        self.ctx.module.function_mut(self.func).emit(opcode, &words);
        id
    }

    fn load(&mut self, t: Ty, pointer: Id) -> Val {
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::LOAD, result_ty, &[pointer]);
        mk(t, id)
    }

    fn store(&mut self, pointer: Id, value: Val) {
        self.ctx
            .module
            .function_mut(self.func)
            .emit(op::STORE, &[pointer, value.id]);
    }

    fn splat_id(&mut self, scalar: Kind, width: u8, id: Id) -> Id {
        if width == 1 {
            return id;
        }
        let operands = vec![id; usize::from(width)];
        let result_ty = self.type_id(ty(scalar, width));
        self.emit_result(op::COMPOSITE_CONSTRUCT, result_ty, &operands)
    }

    fn vec_splat_impl(&mut self, scalar: Kind, width: u8, v: Val) -> Val {
        if width == 1 {
            return mk(ty(scalar, 1), v.id);
        }
        let id = self.splat_id(scalar, width, v.id);
        mk(ty(scalar, width), id)
    }

    fn flatten_parts(&mut self, t: Ty, parts: &[Val]) -> Val {
        let mut operands: Vec<u32> = Vec::new();
        for part in parts {
            if part.ty.width == 1 {
                operands.push(part.id);
            } else {
                let scalar_t = ty(part.ty.scalar, 1);
                let scalar_ty = self.type_id(scalar_t);
                for component_index in 0..part.ty.width {
                    let extracted = self.emit_result(
                        op::COMPOSITE_EXTRACT,
                        scalar_ty,
                        &[part.id, u32::from(component_index)],
                    );
                    operands.push(extracted);
                }
            }
        }
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::COMPOSITE_CONSTRUCT, result_ty, &operands);
        mk(t, id)
    }

    fn copy_vec_impl(&mut self, t: Ty, v: Val) -> Val {
        if v.ty.width == 1 {
            return self.vec_splat_impl(t.scalar, t.width, v);
        }
        if v.ty.width == t.width {
            return mk(t, v.id);
        }
        self.flatten_parts(t, &[v])
    }

    fn component_at_impl(&mut self, v: Val, index: u32) -> Val {
        if v.ty.width == 1 {
            return v;
        }
        let t = ty(v.ty.scalar, 1);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::COMPOSITE_EXTRACT, result_ty, &[v.id, index]);
        mk(t, id)
    }

    fn swizzle_impl(&mut self, v: Val, letters: &str) -> Val {
        if letters.len() == 1 {
            let ch = letters.chars().next().expect("non-empty swizzle");
            return self.trait_component(v, ch);
        }
        let t = ty(v.ty.scalar, letters.len() as u8);
        let mut operands = vec![v.id, v.id];
        for ch in letters.chars() {
            operands.push(component_index(ch));
        }
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::VECTOR_SHUFFLE, result_ty, &operands);
        mk(t, id)
    }

    fn swizzle_packed_impl(&mut self, v: Val, swap: u8) -> Val {
        let t = ty(v.ty.scalar, 4);
        let operands = [
            v.id,
            v.id,
            u32::from(swap & 3),
            u32::from((swap >> 2) & 3),
            u32::from((swap >> 4) & 3),
            u32::from((swap >> 6) & 3),
        ];
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::VECTOR_SHUFFLE, result_ty, &operands);
        mk(t, id)
    }

    fn trait_component(&mut self, v: Val, letter: char) -> Val {
        self.component_at_impl(v, component_index(letter))
    }

    fn cast_to_f32_impl(&mut self, v: Val) -> Val {
        let t = ty(Kind::F32, v.ty.width);
        let result_ty = self.type_id(t);
        if v.ty.scalar == Kind::F32 {
            return mk(t, v.id);
        }
        let opcode = if v.ty.scalar == Kind::U32 {
            op::CONVERT_U_TO_F
        } else {
            op::CONVERT_S_TO_F
        };
        let id = self.emit_result(opcode, result_ty, &[v.id]);
        mk(t, id)
    }

    fn float_to_int_helper(&mut self, width: u8) -> Id {
        if self.ctx.float_to_int[usize::from(width)] != 0 {
            return self.ctx.float_to_int[usize::from(width)];
        }
        let f32t = ty(Kind::F32, width);
        let i32t = ty(Kind::I32, width);
        let f32ty = self.type_id(f32t);
        let i32ty = self.type_id(i32t);
        let helper = self.ctx.module.create_function(i32ty, &[f32ty]);
        let value_id = self.ctx.module.function(helper).params[0].id;
        let helper_id = self.ctx.module.function(helper).id;
        let mut hem = SpirvEmitter {
            ctx: &mut *self.ctx,
            func: helper,
        };
        let value = mk(f32t, value_id);
        let u32t = ty(Kind::U32, width);
        let bits_ty = hem.type_id(u32t);
        let bits_id = hem.emit_result(op::BITCAST, bits_ty, &[value.id]);
        let mask_c = hem.u32_const(0x7fffffff);
        let mag_mask = hem.vec_splat_impl(Kind::U32, width, mask_c);
        let magnitude = hem.emit_result(op::BITWISE_AND, bits_ty, &[bits_id, mag_mask.id]);
        let inf_c = hem.u32_const(0x7f800000);
        let inf = hem.vec_splat_impl(Kind::U32, width, inf_c);
        let mag_val = mk(u32t, magnitude);
        let nan_cond = hem.cmp(">", mag_val, inf);
        let hi_f = hem.f32_const(2147483648.0);
        let limit_hi = hem.vec_splat_impl(Kind::F32, width, hi_f);
        let lo_f = hem.f32_const(-2147483648.0);
        let limit_lo = hem.vec_splat_impl(Kind::F32, width, lo_f);
        let big = hem.cmp(">=", value.clone(), limit_hi);
        let small = hem.cmp("<=", value.clone(), limit_lo);
        let zero_f_const = hem.f32_const(0.0);
        let zero_f = hem.vec_splat_impl(Kind::F32, width, zero_f_const);
        let min_f_const = hem.f32_const(-2147483648.0);
        let min_f = hem.vec_splat_impl(Kind::F32, width, min_f_const);
        let not_convertible = hem.logical("||", nan_cond.clone(), big.clone());
        let safe_high = hem.select(value, zero_f, not_convertible);
        let safe_input = hem.select(safe_high, min_f, small.clone());
        let converted = hem.emit_result(op::CONVERT_F_TO_S, i32ty, &[safe_input.id]);
        let max_v = hem.i32_const(2147483647);
        let max_val = hem.vec_splat_impl(Kind::I32, width, max_v);
        let min_v = hem.i32_const(-2147483648);
        let min_val = hem.vec_splat_impl(Kind::I32, width, min_v);
        let zero_v = hem.i32_const(0);
        let zero_val = hem.vec_splat_impl(Kind::I32, width, zero_v);
        let r1 = hem.select(mk(i32t, converted), max_val, big);
        let r2 = hem.select(r1, min_val, small);
        let r3 = hem.select(r2, zero_val, nan_cond);
        hem.emit_raw(op::RETURN_VALUE, &[r3.id]);
        hem.ctx.module.function_mut(helper).terminated = true;
        hem.ctx.module.finish_function(helper);
        self.ctx.float_to_int[usize::from(width)] = helper_id;
        helper_id
    }

    fn emit_raw(&mut self, opcode: u16, operands: &[u32]) {
        self.ctx
            .module
            .function_mut(self.func)
            .emit(opcode, operands);
    }

    fn cast_to_i32_impl(&mut self, v: Val) -> Val {
        let width = v.ty.width;
        let helper = self.float_to_int_helper(width);
        let t = ty(Kind::I32, width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::FUNCTION_CALL, result_ty, &[helper, v.id]);
        mk(t, id)
    }

    fn cast_s32_to_u32_impl(&mut self, v: Val) -> Val {
        let t = ty(Kind::U32, v.ty.width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::BITCAST, result_ty, &[v.id]);
        mk(t, id)
    }

    fn cast_u32_to_i32_impl(&mut self, v: Val) -> Val {
        let t = ty(Kind::I32, v.ty.width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::BITCAST, result_ty, &[v.id]);
        mk(t, id)
    }

    fn negated_as_u32_impl(&mut self, v: Val) -> Val {
        let signed_t = ty(Kind::I32, v.ty.width);
        let signed_ty = self.type_id(signed_t);
        let neg = self.emit_result(op::S_NEGATE, signed_ty, &[v.id]);
        let t = ty(Kind::U32, v.ty.width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::BITCAST, result_ty, &[neg]);
        mk(t, id)
    }

    fn dynamic_extract(&mut self, v: Val, index_id: Id) -> Val {
        let t = ty(v.ty.scalar, 1);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::VECTOR_EXTRACT_DYNAMIC, result_ty, &[v.id, index_id]);
        mk(t, id)
    }

    fn extract_composite(&mut self, value_id: Id, result_t: Ty, index: u32) -> Val {
        let result_ty = self.type_id(result_t);
        let id = self.emit_result(op::COMPOSITE_EXTRACT, result_ty, &[value_id, index]);
        mk(result_t, id)
    }

    fn call_typed(&mut self, helper: Id, result_type: Id, args: &[Val]) -> Id {
        let mut operands = Vec::with_capacity(args.len() + 1);
        operands.push(helper);
        for arg in args {
            operands.push(arg.id);
        }
        self.emit_result(op::FUNCTION_CALL, result_type, &operands)
    }

    fn call_helper(&mut self, helper: Id, result_t: Ty, args: &[Val]) -> Val {
        let result_type = self.type_id(result_t);
        let id = self.call_typed(helper, result_type, args);
        mk(result_t, id)
    }

    fn uniform_member(&mut self, member: u32, t: Ty) -> Val {
        let vec_ty = self.type_id(t);
        let ptr_ty = self.ctx.module.type_pointer(StorageClass::Uniform, vec_ty);
        let index = self.u32_const(member);
        let uniform_var = self.ctx.uniform_var;
        let ptr = self.emit_result(op::ACCESS_CHAIN, ptr_ty, &[uniform_var, index.id]);
        self.load(t, ptr)
    }

    fn uniform_array_elem(&mut self, member: u32, elem_t: Ty, index_id: Id) -> Val {
        let vec_ty = self.type_id(elem_t);
        let ptr_ty = self.ctx.module.type_pointer(StorageClass::Uniform, vec_ty);
        let member_id = self.u32_const(member);
        let uniform_var = self.ctx.uniform_var;
        let ptr = self.emit_result(
            op::ACCESS_CHAIN,
            ptr_ty,
            &[uniform_var, member_id.id, index_id],
        );
        self.load(elem_t, ptr)
    }

    fn array_elem_ptr(&mut self, base: Id, elem_t: Ty, index_id: Id) -> Id {
        let elem_ty = self.type_id(elem_t);
        let ptr_ty = self
            .ctx
            .module
            .type_pointer(StorageClass::Function, elem_ty);
        self.emit_result(op::ACCESS_CHAIN, ptr_ty, &[base, index_id])
    }

    fn load_array_elem(&mut self, base: Id, elem_t: Ty, index_id: Id) -> Val {
        let ptr = self.array_elem_ptr(base, elem_t, index_id);
        self.load(elem_t, ptr)
    }

    fn store_array_elem(&mut self, base: Id, elem_t: Ty, index_id: Id, value: Val) {
        let ptr = self.array_elem_ptr(base, elem_t, index_id);
        self.store(ptr, value);
    }

    fn adapt_binary(&mut self, a: Val, b: Val) -> BinOperands {
        let width = a.ty.width.max(b.ty.width);
        let scalar = if a.ty.width >= b.ty.width {
            a.ty.scalar
        } else {
            b.ty.scalar
        };
        let a_id = if a.ty.width < width {
            self.splat_id(a.ty.scalar, width, a.id)
        } else {
            a.id
        };
        let b_id = if b.ty.width < width {
            self.splat_id(b.ty.scalar, width, b.id)
        } else {
            b.id
        };
        BinOperands {
            scalar,
            width,
            a: a_id,
            b: b_id,
        }
    }

    fn binary_result(&mut self, opcode: u16, a: Val, b: Val) -> Val {
        let ops = self.adapt_binary(a, b);
        let t = ty(ops.scalar, ops.width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(opcode, result_ty, &[ops.a, ops.b]);
        mk(t, id)
    }

    fn add_impl(&mut self, a: Val, b: Val) -> Val {
        let scalar = if a.ty.width >= b.ty.width {
            a.ty.scalar
        } else {
            b.ty.scalar
        };
        let opcode = if scalar == Kind::F32 {
            op::F_ADD
        } else {
            op::I_ADD
        };
        self.binary_result(opcode, a, b)
    }

    fn sub_impl(&mut self, a: Val, b: Val) -> Val {
        let scalar = if a.ty.width >= b.ty.width {
            a.ty.scalar
        } else {
            b.ty.scalar
        };
        let opcode = if scalar == Kind::F32 {
            op::F_SUB
        } else {
            op::I_SUB
        };
        self.binary_result(opcode, a, b)
    }

    fn mul_impl(&mut self, a: Val, b: Val) -> Val {
        let scalar = if a.ty.width >= b.ty.width {
            a.ty.scalar
        } else {
            b.ty.scalar
        };
        let opcode = if scalar == Kind::F32 {
            op::F_MUL
        } else {
            op::I_MUL
        };
        self.binary_result(opcode, a, b)
    }

    fn div_impl(&mut self, a: Val, b: Val) -> Val {
        let scalar = if a.ty.width >= b.ty.width {
            a.ty.scalar
        } else {
            b.ty.scalar
        };
        if scalar == Kind::F32 {
            return self.binary_result(op::F_DIV, a, b);
        }
        let ops = self.adapt_binary(a, b);
        let t = ty(ops.scalar, ops.width);
        let result_ty = self.type_id(t);
        let zero_const = if ops.scalar == Kind::I32 {
            self.i32_const(0)
        } else {
            self.u32_const(0)
        };
        let zero = self.vec_splat_impl(ops.scalar, ops.width, zero_const);
        let one_const = if ops.scalar == Kind::I32 {
            self.i32_const(1)
        } else {
            self.u32_const(1)
        };
        let one = self.vec_splat_impl(ops.scalar, ops.width, one_const);
        let b_val = mk(t, ops.b);
        let divisor_zero = self.cmp_impl("==", b_val.clone(), zero);
        let mut bad = divisor_zero.clone();
        if ops.scalar == Kind::I32 {
            let min_const = self.i32_const(-2147483648);
            let min_val = self.vec_splat_impl(Kind::I32, ops.width, min_const);
            let neg_one_const = self.i32_const(-1);
            let neg_one = self.vec_splat_impl(Kind::I32, ops.width, neg_one_const);
            let divisor_minus_one = self.cmp_impl("==", b_val.clone(), neg_one);
            let a_val = mk(t, ops.a);
            let dividend_min = self.cmp_impl("==", a_val, min_val);
            let overflow = self.logical_impl("&&", divisor_minus_one, dividend_min);
            bad = self.logical_impl("||", divisor_zero, overflow);
        }
        let safe_b = self.select_impl(b_val, one, bad);
        let opcode = if ops.scalar == Kind::I32 {
            op::S_DIV
        } else {
            op::U_DIV
        };
        let id = self.emit_result(opcode, result_ty, &[ops.a, safe_b.id]);
        mk(t, id)
    }

    fn rem_impl(&mut self, a: Val, b: Val) -> Val {
        let ops = self.adapt_binary(a, b);
        let t = ty(ops.scalar, ops.width);
        let result_ty = self.type_id(t);
        let zero_const = if ops.scalar == Kind::I32 {
            self.i32_const(0)
        } else {
            self.u32_const(0)
        };
        let zero = self.vec_splat_impl(ops.scalar, ops.width, zero_const);
        let one_const = if ops.scalar == Kind::I32 {
            self.i32_const(1)
        } else {
            self.u32_const(1)
        };
        let one = self.vec_splat_impl(ops.scalar, ops.width, one_const);
        let b_val = mk(t, ops.b);
        let divisor_zero = self.cmp_impl("==", b_val.clone(), zero.clone());
        let mut bad = divisor_zero.clone();
        if ops.scalar == Kind::I32 {
            let min_const = self.i32_const(-2147483648);
            let min_val = self.vec_splat_impl(Kind::I32, ops.width, min_const);
            let neg_one_const = self.i32_const(-1);
            let neg_one = self.vec_splat_impl(Kind::I32, ops.width, neg_one_const);
            let divisor_minus_one = self.cmp_impl("==", b_val.clone(), neg_one);
            let a_val = mk(t, ops.a);
            let dividend_min = self.cmp_impl("==", a_val, min_val);
            let overflow = self.logical_impl("&&", divisor_minus_one, dividend_min);
            bad = self.logical_impl("||", divisor_zero, overflow);
        }
        let safe_b = self.select_impl(b_val.clone(), one, bad.clone());
        let opcode = if ops.scalar == Kind::I32 {
            op::S_REM
        } else {
            op::U_MOD
        };
        let remainder = self.emit_result(opcode, result_ty, &[ops.a, safe_b.id]);
        let result = mk(t, remainder);
        self.select_impl(result, zero, bad)
    }

    fn bit_and_impl(&mut self, a: Val, b: Val) -> Val {
        self.binary_result(op::BITWISE_AND, a, b)
    }

    fn bit_or_impl(&mut self, a: Val, b: Val) -> Val {
        self.binary_result(op::BITWISE_OR, a, b)
    }

    fn bit_or_list_impl(&mut self, parts: &[Val]) -> Val {
        let mut result = parts[0].clone();
        for part in &parts[1..] {
            result = self.bit_or_impl(result, part.clone());
        }
        result
    }

    fn shl_impl(&mut self, a: Val, b: Val) -> Val {
        let width = a.ty.width;
        let mut shift_id = b.id;
        if b.ty.width < width {
            shift_id = self.splat_id(Kind::U32, width, shift_id);
        }
        let mask_const = self.u32_const(31);
        let mask = self.vec_splat_impl(Kind::U32, width, mask_const);
        let uvec_ty = self.type_id(ty(Kind::U32, width));
        let masked = self.emit_result(op::BITWISE_AND, uvec_ty, &[shift_id, mask.id]);
        let result_ty = self.type_id(a.ty);
        let id = self.emit_result(op::SHIFT_LEFT_LOGICAL, result_ty, &[a.id, masked]);
        mk(a.ty, id)
    }

    fn shr_impl(&mut self, a: Val, b: Val) -> Val {
        let width = a.ty.width;
        let mut shift_id = b.id;
        if b.ty.width < width {
            shift_id = self.splat_id(Kind::U32, width, shift_id);
        }
        let mask_const = self.u32_const(31);
        let mask = self.vec_splat_impl(Kind::U32, width, mask_const);
        let uvec_ty = self.type_id(ty(Kind::U32, width));
        let masked = self.emit_result(op::BITWISE_AND, uvec_ty, &[shift_id, mask.id]);
        let opcode = if a.ty.scalar == Kind::I32 {
            op::SHIFT_RIGHT_ARITHMETIC
        } else {
            op::SHIFT_RIGHT_LOGICAL
        };
        let result_ty = self.type_id(a.ty);
        let id = self.emit_result(opcode, result_ty, &[a.id, masked]);
        mk(a.ty, id)
    }

    fn cmp_impl(&mut self, cmp: &str, a: Val, b: Val) -> Val {
        let ops = self.adapt_binary(a, b);
        let bool_t = ty(Kind::Boolean, ops.width);
        let opcode = match ops.scalar {
            Kind::I32 => match cmp {
                "==" => op::I_EQUAL,
                "!=" => op::I_NOT_EQUAL,
                "<" => op::S_LESS_THAN,
                "<=" => op::S_LESS_THAN_EQUAL,
                ">" => op::S_GREATER_THAN,
                _ => op::S_GREATER_THAN_EQUAL,
            },
            Kind::U32 => match cmp {
                "==" => op::I_EQUAL,
                "!=" => op::I_NOT_EQUAL,
                "<" => op::U_LESS_THAN,
                "<=" => op::U_LESS_THAN_EQUAL,
                ">" => op::U_GREATER_THAN,
                _ => op::U_GREATER_THAN_EQUAL,
            },
            Kind::F32 => match cmp {
                "==" => op::F_ORD_EQUAL,
                "!=" => op::F_UNORD_NOT_EQUAL,
                "<" => op::F_ORD_LESS_THAN,
                "<=" => op::F_ORD_LESS_THAN_EQUAL,
                ">" => op::F_ORD_GREATER_THAN,
                _ => op::F_ORD_GREATER_THAN_EQUAL,
            },
            Kind::Boolean => panic!("boolean cmp"),
        };
        let result_ty = self.type_id(bool_t);
        let id = self.emit_result(opcode, result_ty, &[ops.a, ops.b]);
        mk(bool_t, id)
    }

    fn logical_impl(&mut self, logical: &str, a: Val, b: Val) -> Val {
        let width = a.ty.width.max(b.ty.width);
        let a_id = if a.ty.width < width {
            self.splat_id(Kind::Boolean, width, a.id)
        } else {
            a.id
        };
        let b_id = if b.ty.width < width {
            self.splat_id(Kind::Boolean, width, b.id)
        } else {
            b.id
        };
        let opcode = match logical {
            "&&" => op::LOGICAL_AND,
            "||" => op::LOGICAL_OR,
            "==" => op::LOGICAL_EQUAL,
            _ => op::LOGICAL_NOT_EQUAL,
        };
        let t = ty(Kind::Boolean, width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(opcode, result_ty, &[a_id, b_id]);
        mk(t, id)
    }

    fn logical_not_impl(&mut self, v: Val) -> Val {
        let result_ty = self.type_id(v.ty);
        let id = self.emit_result(op::LOGICAL_NOT, result_ty, &[v.id]);
        mk(v.ty, id)
    }

    fn select_impl(&mut self, on_false: Val, on_true: Val, condition: Val) -> Val {
        let width = on_false.ty.width;
        let mut cond_id = condition.id;
        if width > 1 && condition.ty.width < width {
            cond_id = self.splat_id(Kind::Boolean, width, cond_id);
        }
        let result_ty = self.type_id(on_false.ty);
        let id = self.emit_result(op::SELECT, result_ty, &[cond_id, on_true.id, on_false.id]);
        mk(on_false.ty, id)
    }

    fn ext_inst_impl(&mut self, instruction: u32, result_t: Ty, operands: &[u32]) -> Val {
        let glsl = self.ctx.module.glsl_ext();
        let mut words = vec![glsl, instruction];
        words.extend_from_slice(operands);
        let result_ty = self.type_id(result_t);
        let id = self.emit_result(op::EXT_INST, result_ty, &words);
        mk(result_t, id)
    }

    fn adapt_same_width(&mut self, target: Ty, v: Val) -> Id {
        if v.ty.width == target.width {
            v.id
        } else {
            self.splat_id(v.ty.scalar, target.width, v.id)
        }
    }

    fn clamp_impl(&mut self, x: Val, lo: Val, hi: Val) -> Val {
        let lo_id = self.adapt_same_width(x.ty, lo);
        let hi_id = self.adapt_same_width(x.ty, hi);
        let inst = match x.ty.scalar {
            Kind::F32 => glsl::F_CLAMP,
            Kind::I32 => glsl::S_CLAMP,
            Kind::U32 => glsl::U_CLAMP,
            Kind::Boolean => panic!("boolean clamp"),
        };
        self.ext_inst_impl(inst, x.ty, &[x.id, lo_id, hi_id])
    }

    fn min_impl(&mut self, a: Val, b: Val) -> Val {
        let b_id = self.adapt_same_width(a.ty, b);
        let inst = match a.ty.scalar {
            Kind::F32 => glsl::F_MIN,
            Kind::I32 => glsl::S_MIN,
            Kind::U32 => glsl::U_MIN,
            Kind::Boolean => panic!("boolean min"),
        };
        self.ext_inst_impl(inst, a.ty, &[a.id, b_id])
    }

    fn max_impl(&mut self, a: Val, b: Val) -> Val {
        let b_id = self.adapt_same_width(a.ty, b);
        let inst = match a.ty.scalar {
            Kind::F32 => glsl::F_MAX,
            Kind::I32 => glsl::S_MAX,
            Kind::U32 => glsl::U_MAX,
            Kind::Boolean => panic!("boolean max"),
        };
        self.ext_inst_impl(inst, a.ty, &[a.id, b_id])
    }

    fn floor_impl(&mut self, x: Val) -> Val {
        self.ext_inst_impl(glsl::FLOOR, x.ty, &[x.id])
    }

    fn round_impl(&mut self, x: Val) -> Val {
        self.ext_inst_impl(glsl::ROUND_EVEN, x.ty, &[x.id])
    }

    fn exp2_impl(&mut self, x: Val) -> Val {
        self.ext_inst_impl(glsl::EXP2, x.ty, &[x.id])
    }

    fn sqrt_impl(&mut self, x: Val) -> Val {
        self.ext_inst_impl(glsl::SQRT, x.ty, &[x.id])
    }

    fn ceil_impl(&mut self, x: Val) -> Val {
        self.ext_inst_impl(glsl::CEIL, x.ty, &[x.id])
    }

    fn length_impl(&mut self, x: Val) -> Val {
        self.ext_inst_impl(glsl::LENGTH, ty(Kind::F32, 1), &[x.id])
    }

    fn normalize_impl(&mut self, x: Val) -> Val {
        self.ext_inst_impl(glsl::NORMALIZE, x.ty, &[x.id])
    }

    fn dot_impl(&mut self, a: Val, b: Val) -> Val {
        if a.ty.scalar == Kind::F32 {
            let result_t = ty(Kind::F32, 1);
            let result_ty = self.type_id(result_t);
            let id = self.emit_result(op::DOT, result_ty, &[a.id, b.id]);
            return mk(result_t, id);
        }
        let scalar_t = ty(a.ty.scalar, 1);
        let scalar_ty = self.type_id(scalar_t);
        let width = a.ty.width;
        let mut result: Id = 0;
        for index in 0..width {
            let ac = self.emit_result(op::COMPOSITE_EXTRACT, scalar_ty, &[a.id, u32::from(index)]);
            let bc = self.emit_result(op::COMPOSITE_EXTRACT, scalar_ty, &[b.id, u32::from(index)]);
            let prod = self.emit_result(op::I_MUL, scalar_ty, &[ac, bc]);
            if index == 0 {
                result = prod;
            } else {
                result = self.emit_result(op::I_ADD, scalar_ty, &[result, prod]);
            }
        }
        mk(scalar_t, result)
    }

    fn dpdx_impl(&mut self, x: Val) -> Val {
        self.ctx
            .module
            .add_capability(Capability::DerivativeControl);
        let result_ty = self.type_id(x.ty);
        let id = self.emit_result(op::DP_DX_COARSE, result_ty, &[x.id]);
        mk(x.ty, id)
    }

    fn dpdy_impl(&mut self, x: Val) -> Val {
        self.ctx
            .module
            .add_capability(Capability::DerivativeControl);
        let result_ty = self.type_id(x.ty);
        let id = self.emit_result(op::DP_DY_COARSE, result_ty, &[x.id]);
        mk(x.ty, id)
    }

    fn zero_nan_impl(&mut self, x: Val) -> Val {
        let u32_t = ty(Kind::U32, 1);
        let u32_ty = self.type_id(u32_t);
        let bits_id = self.emit_result(op::BITCAST, u32_ty, &[x.id]);
        let mask_id = self.u32_const(0x7fffffff);
        let magnitude = self.emit_result(op::BITWISE_AND, u32_ty, &[bits_id, mask_id.id]);
        let magnitude_v = mk(u32_t, magnitude);
        let inf_id = self.u32_const(0x7f800000);
        let inf_v = mk(u32_t, inf_id.id);
        let too_large = self.cmp_impl(">", magnitude_v, inf_v);
        let zero = self.f32_const(0.0);
        self.select_impl(x, zero, too_large)
    }

    fn coord24_impl(&mut self, x: Val) -> Val {
        let amount_const = self.u32_const(8);
        let amount = self.vec_splat_impl(Kind::U32, x.ty.width, amount_const);
        let shifted = self.shl_impl(x, amount.clone());
        self.shr_impl(shifted, amount)
    }

    fn regular_texels_impl(&mut self, stq: Val, size: Val) -> Val {
        let raw = self.swizzle_impl(stq.clone(), "xy");
        let z = self.trait_component(stq, 'z');
        let zero = self.f32_const(0.0);
        let not_zero = self.cmp_impl("!=", z.clone(), zero);
        let divided = self.div_impl(raw.clone(), z);
        let selected = self.select_impl(raw, divided, not_zero);
        self.mul_impl(selected, size)
    }

    fn texture_image(&mut self, map: u8, replacement: bool) -> Id {
        if replacement {
            self.ctx.replacement_image[usize::from(map)]
        } else {
            self.ctx.map_image[usize::from(map)]
        }
    }

    fn query_image_size(&mut self, image_var: Id) -> Val {
        self.ctx.module.add_capability(Capability::ImageQuery);
        let image_ty = self.ctx.image_ty;
        let image = self.emit_result(op::LOAD, image_ty, &[image_var]);
        let uvec2_t = ty(Kind::U32, 2);
        let uvec2_ty = self.type_id(uvec2_t);
        let zero = self.u32_const(0);
        let size_u = self.emit_result(op::IMAGE_QUERY_SIZE_LOD, uvec2_ty, &[image, zero.id]);
        let fvec2_t = ty(Kind::F32, 2);
        let fvec2_ty = self.type_id(fvec2_t);
        let size_f = self.emit_result(op::CONVERT_U_TO_F, fvec2_ty, &[size_u]);
        mk(fvec2_t, size_f)
    }

    fn sampled_image_for(&mut self, map: u8, replacement: bool, minify: bool) -> Id {
        let image_var = self.texture_image(map, replacement);
        let image_ty = self.ctx.image_ty;
        let image = self.emit_result(op::LOAD, image_ty, &[image_var]);
        let sampler_ty = self.ctx.sampler_ty;
        let sampler_var = if minify {
            self.ctx.min_sampler[usize::from(map)]
        } else {
            self.ctx.map_sampler[usize::from(map)]
        };
        let sampler = self.emit_result(op::LOAD, sampler_ty, &[sampler_var]);
        let sampled_ty = self.ctx.sampled_image_ty;
        self.emit_result(op::SAMPLED_IMAGE, sampled_ty, &[image, sampler])
    }

    fn sample_grad_impl(&mut self, map: u8, replacement: bool, uv: Val, dx: Val, dy: Val) -> Val {
        let sampled = self.sampled_image_for(map, replacement, false);
        let result_t = ty(Kind::F32, 4);
        let result_ty = self.type_id(result_t);
        let id = self.emit_result(
            op::IMAGE_SAMPLE_EXPLICIT_LOD,
            result_ty,
            &[sampled, uv.id, 4, dx.id, dy.id],
        );
        mk(result_t, id)
    }

    fn sample_at_level(
        &mut self,
        map: u8,
        replacement: bool,
        uv: Val,
        mip: Val,
        minify: bool,
    ) -> Val {
        let sampled = self.sampled_image_for(map, replacement, minify);
        let lod = self.cast_to_f32_impl(mip);
        let result_t = ty(Kind::F32, 4);
        let result_ty = self.type_id(result_t);
        let id = self.emit_result(
            op::IMAGE_SAMPLE_EXPLICIT_LOD,
            result_ty,
            &[sampled, uv.id, 2, lod.id],
        );
        mk(result_t, id)
    }

    fn float_to_u32_impl(&mut self, value: Val) -> Val {
        let t = ty(Kind::U32, value.ty.width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::CONVERT_F_TO_U, result_ty, &[value.id]);
        mk(t, id)
    }

    fn lod16_impl(
        &mut self,
        dx: Val,
        dy: Val,
        divisor: Val,
        scale: Val,
        bias: Val,
        mode: Val,
    ) -> Val {
        if self.ctx.lod16 == 0 {
            let helper = gen_lod16(self.ctx);
            self.ctx.lod16 = helper;
        }
        let helper = self.ctx.lod16;
        self.call_helper(
            helper,
            ty(Kind::I32, 1),
            &[dx, dy, divisor, scale, bias, mode],
        )
    }

    fn quantized_sample_impl(&mut self, map: u8, uv: Val, lod: Val, mode: Val) -> Val {
        self.quantized_sample_for(map, false, uv, lod, mode)
    }

    fn quantized_sample_for(
        &mut self,
        map: u8,
        replacement: bool,
        uv: Val,
        lod: Val,
        mode: Val,
    ) -> Val {
        let slot = usize::from(replacement);
        let map_index = usize::from(map);
        let mut helper = self.ctx.lod_sample[slot][map_index];
        if helper == 0 {
            helper = gen_lod_sample(self.ctx, map, replacement);
            self.ctx.lod_sample[slot][map_index] = helper;
        }
        self.call_helper(helper, ty(Kind::F32, 4), &[uv, lod, mode])
    }

    fn sample_direct_impl(&mut self, map: u8, uv: Val, first: Val, second: Val) -> Val {
        let helper = self.get_sample_direct(map);
        let result_t = ty(Kind::F32, 4);
        let result_ty = self.type_id(result_t);
        let args = &[helper, uv.id, first.id, second.id];
        // FunctionCall result type, result id, then operands: use call_typed shape.
        let id = self.emit_result(op::FUNCTION_CALL, result_ty, args);
        mk(result_t, id)
    }

    fn uniform_impl(&mut self, field_name: UniformField, index: Option<u32>) -> Val {
        if let (UniformField::ZOffset, Some(at)) = (field_name, index) {
            let base = self.uniform_member(9, ty(Kind::I32, 4));
            return self.component_at_impl(base, at);
        }
        let t = match field_name {
            UniformField::Colours
            | UniformField::Constants
            | UniformField::Matrices
            | UniformField::AlphaRefs
            | UniformField::FogZ
            | UniformField::FogColour
            | UniformField::ZOffset => ty(Kind::I32, 4),
            UniformField::CoordSizes | UniformField::MapSizes | UniformField::FogParams => {
                ty(Kind::F32, 4)
            }
        };
        let member = match field_name {
            UniformField::Colours => 0,
            UniformField::Constants => 1,
            UniformField::Matrices => 2,
            UniformField::CoordSizes => 3,
            UniformField::MapSizes => 4,
            UniformField::AlphaRefs => 5,
            UniformField::FogParams => 6,
            UniformField::FogZ => 7,
            UniformField::FogColour => 8,
            UniformField::ZOffset => 9,
        };
        if let Some(at) = index {
            let index_id = self.u32_const(at);
            self.uniform_array_elem(member, t, index_id.id)
        } else {
            self.uniform_member(member, t)
        }
    }

    fn input_raster_impl(&mut self, index: u8) -> Val {
        let pointer = self.ctx.frag_in_raster[usize::from(index)];
        self.load(ty(Kind::F32, 4), pointer)
    }

    fn input_stq_impl(&mut self, index: u8) -> Val {
        let pointer = self.ctx.frag_in_stq[usize::from(index)];
        self.load(ty(Kind::F32, 3), pointer)
    }

    fn input_position_z_impl(&mut self) -> Val {
        let pointer = self.ctx.frag_in_position;
        let pos = self.load(ty(Kind::F32, 4), pointer);
        self.trait_component(pos, 'z')
    }

    fn input_sample_depth_impl(&mut self) -> Val {
        let pointer = self.ctx.frag_in_sample_depth;
        self.load(ty(Kind::F32, 1), pointer)
    }

    fn declare_var_impl(&mut self, name: &str, t: Ty, init: Option<Val>) -> Var {
        let _ = name;
        let ty_id = self.type_id(t);
        let func = self.func;
        let ptr = self.ctx.module.fn_function_variable(func, ty_id);
        if let Some(value) = init {
            self.store(ptr, value);
        }
        Var {
            ty: t,
            text: String::new(),
            id: ptr,
        }
    }

    fn logic_previous_impl(&mut self) -> Val {
        let ms = self.ctx.logic_sample != 0;
        let pos_ptr = self.ctx.frag_in_position;
        let pos = self.load(ty(Kind::F32, 4), pos_ptr);
        let xy = self.swizzle_impl(pos, "xy");
        let at = self.float_to_u32_impl(xy);
        let image_ty = if ms {
            self.ctx.ms_image_ty
        } else {
            self.ctx.image_ty
        };
        let logic_image = self.ctx.logic_image;
        let image = self.emit_result(op::LOAD, image_ty, &[logic_image]);
        let index = if ms {
            let ptr = self.ctx.logic_sample;
            self.load(ty(Kind::I32, 1), ptr)
        } else {
            self.i32_const(0)
        };
        let t = ty(Kind::F32, 4);
        let result_ty = self.type_id(t);
        let mask = if ms { 64 } else { 2 };
        let id = self.emit_result(op::IMAGE_FETCH, result_ty, &[image, at.id, mask, index.id]);
        mk(t, id)
    }

    fn build_anisotropic(&mut self, map: u8, replacement: bool) -> Id {
        let f32t = ty(Kind::F32, 1);
        let vec2f = ty(Kind::F32, 2);
        let vec4f = ty(Kind::F32, 4);
        let vec4_id = self.type_id(vec4f);
        let vec2_id = self.type_id(vec2f);
        let f32_id = self.type_id(f32t);
        let helper = self
            .ctx
            .module
            .create_function(vec4_id, &[vec2_id, vec2_id, vec2_id, f32_id, vec2_id]);
        let helper_id = self.ctx.module.function(helper).id;
        let params: Vec<Id> = self
            .ctx
            .module
            .function(helper)
            .params
            .iter()
            .map(|p| p.id)
            .collect();
        let mut em = SpirvEmitter {
            ctx: &mut *self.ctx,
            func: helper,
        };
        let uv = mk(vec2f, params[0]);
        let dx = mk(vec2f, params[1]);
        let dy = mk(vec2f, params[2]);
        let limit = mk(f32t, params[3]);
        let size = mk(vec2f, params[4]);
        let tex = em.texture_image(map, replacement);
        let physical = em.query_image_size(tex);
        let relative = em.div_impl(size.clone(), physical.clone());
        let base_dx = em.mul_impl(dx.clone(), relative.clone());
        let base_dy = em.mul_impl(dy.clone(), relative);
        let x = em.mul_impl(dx, size.clone());
        let y = em.mul_impl(dy, size.clone());
        let dot_x = em.dot_impl(x.clone(), x.clone());
        let dot_y = em.dot_impl(y.clone(), y.clone());
        let max_dot = em.max_impl(dot_x, dot_y);
        let one = em.f32_const(1.0);
        let cond1_cmp = em.cmp_impl(">", max_dot, one);
        let cond1 = em.logical_not_impl(cond1_cmp);
        em.if_start_impl(cond1);
        let base_sample = em.sample_grad_impl(
            map,
            replacement,
            uv.clone(),
            base_dx.clone(),
            base_dy.clone(),
        );
        em.emit_raw(op::RETURN_VALUE, &[base_sample.id]);
        em.ctx.module.function_mut(helper).terminated = true;
        em.end_if_impl();
        let xx = em.trait_component(x.clone(), 'x');
        let xy = em.trait_component(x, 'y');
        let yx = em.trait_component(y.clone(), 'x');
        let yy = em.trait_component(y, 'y');
        let a_vec = em.flatten_parts(vec2f, &[xx.clone(), yx.clone()]);
        let a = em.dot_impl(a_vec.clone(), a_vec);
        let xx_xy = em.mul_impl(xx.clone(), xy.clone());
        let yx_yy = em.mul_impl(yx.clone(), yy.clone());
        let b = em.add_impl(xx_xy, yx_yy);
        let d_vec = em.flatten_parts(vec2f, &[xy, yy]);
        let d = em.dot_impl(d_vec.clone(), d_vec);
        let a_minus_d = em.sub_impl(a.clone(), d.clone());
        let two = em.f32_const(2.0);
        let two_b = em.mul_impl(two, b.clone());
        let delta_vec = em.flatten_parts(vec2f, &[a_minus_d, two_b.clone()]);
        let delta = em.length_impl(delta_vec);
        let half = em.f32_const(0.5);
        let ad = em.add_impl(a.clone(), d.clone());
        let ad_delta = em.add_impl(ad.clone(), delta.clone());
        let eigenvalue = em.mul_impl(half.clone(), ad_delta);
        let major = em.sqrt_impl(eigenvalue.clone());
        let big = em.f32_const(1.0e12);
        let cond2_cmp = em.cmp_impl("<", major.clone(), big);
        let cond2 = em.logical_not_impl(cond2_cmp);
        em.if_start_impl(cond2);
        let fallback2 = em.sample_grad_impl(
            map,
            replacement,
            uv.clone(),
            base_dx.clone(),
            base_dy.clone(),
        );
        em.emit_raw(op::RETURN_VALUE, &[fallback2.id]);
        em.ctx.module.function_mut(helper).terminated = true;
        em.end_if_impl();
        let ad_minus_delta = em.sub_impl(ad, delta);
        let minor_inner = em.mul_impl(half, ad_minus_delta);
        let zero = em.f32_const(0.0);
        let minor_clamped = em.max_impl(zero, minor_inner);
        let minor = em.sqrt_impl(minor_clamped);
        let one_again = em.f32_const(1.0);
        let max_minor = em.max_impl(one_again, minor.clone());
        let ratio = em.div_impl(major.clone(), max_minor);
        let lo = em.f32_const(1.0);
        let hi = limit;
        let clamped = em.clamp_impl(ratio, lo, hi);
        let taps = em.ceil_impl(clamped);
        let one_c = em.f32_const(1.0);
        let cond3 = em.cmp_impl("<=", taps.clone(), one_c);
        em.if_start_impl(cond3);
        let fallback3 = em.sample_grad_impl(
            map,
            replacement,
            uv.clone(),
            base_dx.clone(),
            base_dy.clone(),
        );
        em.emit_raw(op::RETURN_VALUE, &[fallback3.id]);
        em.ctx.module.function_mut(helper).terminated = true;
        em.end_if_impl();
        let eigenvalue_minus_a = em.sub_impl(eigenvalue.clone(), a.clone());
        let axis_false = em.flatten_parts(vec2f, &[b.clone(), eigenvalue_minus_a]);
        let eigenvalue_minus_d = em.sub_impl(eigenvalue.clone(), d.clone());
        let axis_true = em.flatten_parts(vec2f, &[eigenvalue_minus_d, b]);
        let a_ge_d = em.cmp_impl(">=", a, d);
        let axis = em.select_impl(axis_false, axis_true, a_ge_d);
        let normalized = em.normalize_impl(axis);
        let major_norm = em.mul_impl(normalized, major.clone());
        let span = em.div_impl(major_norm, size.clone());
        let major_over_taps = em.div_impl(major.clone(), taps.clone());
        let width_inner = em.max_impl(minor, major_over_taps);
        let width_floor = em.f32_const(1.0001);
        let width = em.max_impl(width_floor, width_inner);
        let physical_x = em.trait_component(physical.clone(), 'x');
        let physical_y = em.trait_component(physical, 'y');
        let width_physical_x = em.div_impl(width.clone(), physical_x);
        let zero_axis = em.f32_const(0.0);
        let tap_dx = em.flatten_parts(vec2f, &[width_physical_x, zero_axis.clone()]);
        let width_physical_y = em.div_impl(width, physical_y);
        let tap_dy = em.flatten_parts(vec2f, &[zero_axis, width_physical_y]);
        let zero4 = em.f32_const(0.0);
        let zero4vec = em.vec_splat_impl(Kind::F32, 4, zero4);
        let colour_var = em.declare_var_impl("colour", vec4f, Some(zero4vec));
        let zero_f = em.f32_const(0.0);
        let i_var = em.declare_var_impl("i", f32t, Some(zero_f));
        let header = em.ctx.module.new_id();
        let body = em.ctx.module.new_id();
        let continue_label = em.ctx.module.new_id();
        let merge = em.ctx.module.new_id();
        em.ctx.module.function_mut(helper).branch(header);
        em.ctx.module.function_mut(helper).start_block(header);
        let i_load = em.load_var_impl(&i_var);
        let loop_cond = em.cmp_impl("<", i_load, taps.clone());
        em.ctx
            .module
            .function_mut(helper)
            .loop_merge(merge, continue_label);
        em.ctx
            .module
            .function_mut(helper)
            .branch_conditional(loop_cond.id, body, merge);
        em.ctx.module.function_mut(helper).start_block(body);
        let i_value = em.load_var_impl(&i_var);
        let half = em.f32_const(0.5);
        let plus_half = em.add_impl(i_value, half);
        let normalized_t = em.div_impl(plus_half, taps.clone());
        let half_again = em.f32_const(0.5);
        let centered = em.sub_impl(normalized_t, half_again);
        let shift = em.mul_impl(centered, span);
        let shifted_uv = em.add_impl(uv.clone(), shift);
        let sample =
            em.sample_grad_impl(map, replacement, shifted_uv, tap_dx.clone(), tap_dy.clone());
        let old_colour = em.load_var_impl(&colour_var);
        let new_colour = em.add_impl(old_colour, sample);
        em.store(colour_var.id, new_colour);
        em.ctx.module.function_mut(helper).branch(continue_label);
        em.ctx
            .module
            .function_mut(helper)
            .start_block(continue_label);
        let i_old = em.load_var_impl(&i_var);
        let one_f = em.f32_const(1.0);
        let i_next = em.add_impl(i_old, one_f);
        em.store(i_var.id, i_next);
        em.ctx.module.function_mut(helper).branch(header);
        em.ctx.module.function_mut(helper).start_block(merge);
        let total = em.load_var_impl(&colour_var);
        let averaged = em.div_impl(total, taps);
        em.emit_raw(op::RETURN_VALUE, &[averaged.id]);
        em.ctx.module.function_mut(helper).terminated = true;
        em.ctx.module.finish_function(helper);
        helper_id
    }

    #[allow(clippy::too_many_arguments)]
    fn anisotropic_for(
        &mut self,
        map: u8,
        replacement: bool,
        uv: Val,
        dx: Val,
        dy: Val,
        limit: Val,
        size: Val,
    ) -> Val {
        let key = usize::from(map) * 2 + usize::from(replacement);
        if self.ctx.anisotropic[key] == 0 {
            let helper = self.build_anisotropic(map, replacement);
            self.ctx.anisotropic[key] = helper;
        }
        let helper = self.ctx.anisotropic[key];
        let result_t = ty(Kind::F32, 4);
        self.call_helper(helper, result_t, &[uv, dx, dy, limit, size])
    }

    fn get_sample_direct(&mut self, map: u8) -> Id {
        if self.ctx.sample_direct[usize::from(map)] != 0 {
            return self.ctx.sample_direct[usize::from(map)];
        }
        let vec2f = ty(Kind::F32, 2);
        let vec4f = ty(Kind::F32, 4);
        let use_anisotropic =
            self.ctx.anisotropy > 1 && self.ctx.anisotropic_maps & (1 << map) != 0;
        let first_t = if use_anisotropic {
            vec2f
        } else {
            ty(Kind::I32, 1)
        };
        let second_t = if use_anisotropic {
            vec2f
        } else {
            ty(Kind::U32, 1)
        };
        let vec4_id = self.type_id(vec4f);
        let uv_id = self.type_id(vec2f);
        let first_id = self.type_id(first_t);
        let second_id = self.type_id(second_t);
        let helper = self
            .ctx
            .module
            .create_function(vec4_id, &[uv_id, first_id, second_id]);
        let helper_id = self.ctx.module.function(helper).id;
        let params: Vec<Id> = self
            .ctx
            .module
            .function(helper)
            .params
            .iter()
            .map(|p| p.id)
            .collect();
        let mut em = SpirvEmitter {
            ctx: &mut *self.ctx,
            func: helper,
        };
        let uv = mk(vec2f, params[0]);
        let first = mk(first_t, params[1]);
        let second = mk(second_t, params[2]);
        let z_offset = em.uniform_impl(UniformField::ZOffset, None);
        let z_words = em.trait_component(z_offset, 'w');
        let bit_const = em.i32_const(1i32 << map);
        let masked = em.bit_and_impl(z_words, bit_const);
        let zero = em.i32_const(0);
        let enabled = em.cmp_impl("!=", masked, zero);
        em.if_start_impl(enabled);
        let anisotropy = em.ctx.anisotropy;
        let limit = em.f32_const(f32::from(anisotropy));
        let replaced = if use_anisotropic {
            let ms = em.uniform_impl(UniformField::MapSizes, Some(u32::from(map)));
            let size = em.swizzle_impl(ms, "xy");
            em.anisotropic_for(
                map,
                true,
                uv.clone(),
                first.clone(),
                second.clone(),
                limit.clone(),
                size,
            )
        } else {
            em.quantized_sample_for(map, true, uv.clone(), first.clone(), second.clone())
        };
        let replaced_id = replaced.id;
        em.ctx.module.function_mut(helper).return_value(replaced_id);
        em.end_if_impl();
        let original = if use_anisotropic {
            let size = em.texture_size_impl(map, false, false);
            em.anisotropic_for(map, false, uv, first, second, limit, size)
        } else {
            em.quantized_sample_for(map, false, uv, first, second)
        };
        let original_id = original.id;
        em.ctx.module.function_mut(helper).return_value(original_id);
        em.ctx.module.finish_function(helper);
        self.ctx.sample_direct[usize::from(map)] = helper_id;
        helper_id
    }

    fn texture_size_impl(&mut self, map: u8, replacement: bool, _explicit_level: bool) -> Val {
        let image = self.texture_image(map, replacement);
        self.query_image_size(image)
    }

    fn if_start_impl(&mut self, condition: Val) {
        let func = self.func;
        self.ctx.module.fn_if_start(func, condition.id);
    }

    fn else_if_start_impl(&mut self) {
        let func = self.func;
        self.ctx.module.fn_else_if_start(func);
    }

    fn else_if_cond_impl(&mut self, condition: Val) {
        let func = self.func;
        self.ctx.module.fn_else_if_cond(func, condition.id);
    }

    fn else_start_impl(&mut self) {
        let func = self.func;
        self.ctx.module.fn_else_start(func);
    }

    fn end_if_impl(&mut self) {
        let func = self.func;
        self.ctx.module.fn_end_if(func);
    }

    fn load_var_impl(&mut self, v: &Var) -> Val {
        self.load(v.ty, v.id)
    }
}

fn component_index(letter: char) -> u32 {
    match letter {
        'r' | 'x' => 0,
        'g' | 'y' => 1,
        'b' | 'z' => 2,
        'a' | 'w' => 3,
        _ => panic!("component"),
    }
}

impl<'a> Emit for SpirvEmitter<'a> {
    fn type_name(&self, _t: Ty) -> String {
        String::new()
    }

    fn line(&mut self, _text: &str) {}

    fn paren(&mut self, v: Val) -> Val {
        v
    }

    fn bool_const(&mut self, value: bool) -> Val {
        mk(ty(Kind::Boolean, 1), self.ctx.module.constant_bool(value))
    }

    fn i32_const(&mut self, value: i32) -> Val {
        mk(ty(Kind::I32, 1), self.ctx.module.constant_i32(value))
    }

    fn u32_const(&mut self, value: u32) -> Val {
        mk(ty(Kind::U32, 1), self.ctx.module.constant_u32(value))
    }

    fn i32_hex(&mut self, value: u32) -> Val {
        mk(ty(Kind::I32, 1), self.ctx.module.constant_i32(value as i32))
    }

    fn f32_const(&mut self, value: f32) -> Val {
        mk(ty(Kind::F32, 1), self.ctx.module.constant_f32(value))
    }

    fn f32_from_int(&mut self, value: u32) -> Val {
        self.f32_const(value as f32)
    }

    fn vec_splat(&mut self, scalar: Kind, width: u8, v: Val) -> Val {
        self.vec_splat_impl(scalar, width, v)
    }

    fn vec_make(&mut self, t: Ty, parts: &[Val]) -> Val {
        self.flatten_parts(t, parts)
    }

    fn vec_compact(&mut self, t: Ty, parts: &[Val]) -> Val {
        self.flatten_parts(t, parts)
    }

    fn copy_vec(&mut self, t: Ty, v: Val) -> Val {
        self.copy_vec_impl(t, v)
    }

    fn swizzle(&mut self, v: Val, letters: &str) -> Val {
        self.swizzle_impl(v, letters)
    }

    fn component(&mut self, v: Val, letter: char) -> Val {
        self.trait_component(v, letter)
    }

    fn component_at(&mut self, v: Val, index: u32) -> Val {
        self.component_at_impl(v, index)
    }

    fn component_rgba_at(&mut self, v: Val, index: u32) -> Val {
        self.component_at_impl(v, index)
    }

    fn swizzle_packed(&mut self, v: Val, swap: u8) -> Val {
        self.swizzle_packed_impl(v, swap)
    }

    fn cast_to_f32(&mut self, v: Val) -> Val {
        self.cast_to_f32_impl(v)
    }

    fn cast_to_i32(&mut self, v: Val) -> Val {
        self.cast_to_i32_impl(v)
    }

    fn bounded_to_i32(&mut self, v: Val) -> Val {
        let t = ty(Kind::I32, v.ty.width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::CONVERT_F_TO_S, result_ty, &[v.id]);
        mk(t, id)
    }

    fn cast_s32_to_u32(&mut self, v: Val) -> Val {
        self.cast_s32_to_u32_impl(v)
    }

    fn negated_as_u32(&mut self, v: Val) -> Val {
        self.negated_as_u32_impl(v)
    }

    fn binary(&mut self, binary_op: &str, a: Val, b: Val) -> Val {
        match binary_op {
            "+" => self.add_impl(a, b),
            "-" => self.sub_impl(a, b),
            "*" => self.mul_impl(a, b),
            "/" => self.div_impl(a, b),
            "%" => self.rem_impl(a, b),
            "&" => self.bit_and_impl(a, b),
            "|" => self.bit_or_impl(a, b),
            "<<" => self.shl_impl(a, b),
            ">>" => self.shr_impl(a, b),
            _ => panic!("unexpected binary operator"),
        }
    }

    fn add(&mut self, a: Val, b: Val) -> Val {
        self.add_impl(a, b)
    }

    fn sub(&mut self, a: Val, b: Val) -> Val {
        self.sub_impl(a, b)
    }

    fn mul(&mut self, a: Val, b: Val) -> Val {
        self.mul_impl(a, b)
    }

    fn scale_vec(&mut self, a: Val, b: Val) -> Val {
        self.mul_impl(a, b)
    }

    fn div(&mut self, a: Val, b: Val) -> Val {
        self.div_impl(a, b)
    }

    fn rem(&mut self, a: Val, b: Val) -> Val {
        self.rem_impl(a, b)
    }

    fn normalize_depth(&mut self, z: Val) -> Val {
        let f = self.cast_to_f32_impl(z);
        let reciprocal = f32::from_bits(0x3380_0001);
        let c = self.f32_const(reciprocal);
        self.mul_impl(f, c)
    }

    fn bit_and(&mut self, a: Val, b: Val) -> Val {
        self.bit_and_impl(a, b)
    }

    fn bit_or(&mut self, a: Val, b: Val) -> Val {
        self.bit_or_impl(a, b)
    }

    fn bit_or_list(&mut self, parts: &[Val]) -> Val {
        self.bit_or_list_impl(parts)
    }

    fn shl(&mut self, a: Val, b: Val) -> Val {
        self.shl_impl(a, b)
    }

    fn shr(&mut self, a: Val, b: Val) -> Val {
        self.shr_impl(a, b)
    }

    fn cmp(&mut self, cmp_op: &str, a: Val, b: Val) -> Val {
        self.cmp_impl(cmp_op, a, b)
    }

    fn logical(&mut self, logical_op: &str, a: Val, b: Val) -> Val {
        self.logical_impl(logical_op, a, b)
    }

    fn logical_not(&mut self, v: Val) -> Val {
        self.logical_not_impl(v)
    }

    fn select(&mut self, on_false: Val, on_true: Val, condition: Val) -> Val {
        self.select_impl(on_false, on_true, condition)
    }

    fn clamp(&mut self, x: Val, lo: Val, hi: Val) -> Val {
        self.clamp_impl(x, lo, hi)
    }

    fn min(&mut self, a: Val, b: Val) -> Val {
        self.min_impl(a, b)
    }

    fn max(&mut self, a: Val, b: Val) -> Val {
        self.max_impl(a, b)
    }

    fn floor(&mut self, x: Val) -> Val {
        self.floor_impl(x)
    }

    fn round(&mut self, x: Val) -> Val {
        self.round_impl(x)
    }

    fn exp2(&mut self, x: Val) -> Val {
        self.exp2_impl(x)
    }

    fn dot(&mut self, a: Val, b: Val) -> Val {
        self.dot_impl(a, b)
    }

    fn zero_nan(&mut self, x: Val) -> Val {
        self.zero_nan_impl(x)
    }

    fn coord24(&mut self, x: Val) -> Val {
        self.coord24_impl(x)
    }

    fn regular_texels(&mut self, stq: Val, size: Val) -> Val {
        self.regular_texels_impl(stq, size)
    }

    fn dpdx(&mut self, x: Val) -> Val {
        self.dpdx_impl(x)
    }

    fn dpdy(&mut self, x: Val) -> Val {
        self.dpdy_impl(x)
    }

    fn texture_size(&mut self, map: u8, replacement: bool, explicit_level: bool) -> Val {
        self.texture_size_impl(map, replacement, explicit_level)
    }

    fn float_to_u32(&mut self, value: Val) -> Val {
        self.float_to_u32_impl(value)
    }

    fn lod16(&mut self, dx: Val, dy: Val, divisor: Val, scale: Val, bias: Val, mode: Val) -> Val {
        self.lod16_impl(dx, dy, divisor, scale, bias, mode)
    }

    fn quantized_sample(&mut self, map: u8, uv: Val, lod: Val, mode: Val) -> Val {
        self.quantized_sample_impl(map, uv, lod, mode)
    }

    fn sample_level(&mut self, map: u8, replacement: bool, uv: Val) -> Val {
        let zero = self.i32_const(0);
        self.sample_at_level(map, replacement, uv, zero, false)
    }

    fn sample_direct(&mut self, map: u8, uv: Val, first: Val, second: Val) -> Val {
        self.sample_direct_impl(map, uv, first, second)
    }

    fn anisotropic(
        &mut self,
        map: u8,
        uv: Val,
        dx: Val,
        dy: Val,
        anisotropy: u8,
        size: Val,
    ) -> Val {
        let limit = self.f32_const(f32::from(anisotropy));
        self.anisotropic_for(map, false, uv, dx, dy, limit, size)
    }

    fn uniform(&mut self, field_name: UniformField, index: Option<u32>) -> Val {
        self.uniform_impl(field_name, index)
    }

    fn input_raster(&mut self, index: u8) -> Val {
        self.input_raster_impl(index)
    }

    fn input_stq(&mut self, index: u8) -> Val {
        self.input_stq_impl(index)
    }

    fn input_position_z(&mut self) -> Val {
        self.input_position_z_impl()
    }

    fn input_sample_depth(&mut self) -> Val {
        self.input_sample_depth_impl()
    }

    fn let_value(&mut self, _name: &str, value: Val) -> Val {
        value
    }

    fn declare_var(&mut self, name: &str, t: Ty, init: Option<Val>) -> Var {
        self.declare_var_impl(name, t, init)
    }

    fn load_var(&mut self, v: &Var) -> Val {
        self.load_var_impl(v)
    }

    fn assign_var(&mut self, v: &Var, value: Val) {
        self.store(v.id, value);
    }

    fn add_assign(&mut self, v: &Var, value: Val) {
        let loaded = self.load_var_impl(v);
        let sum = self.add_impl(loaded, value);
        self.store(v.id, sum);
    }

    fn set_component(&mut self, v: &Var, letter: char, value: Val) {
        let loaded = self.load_var_impl(v);
        let result_ty = self.type_id(v.ty);
        let index = component_index(letter);
        let id = self.emit_result(
            op::COMPOSITE_INSERT,
            result_ty,
            &[value.id, loaded.id, index],
        );
        self.store(v.id, mk(v.ty, id));
    }

    fn comment(&mut self, _text: &str) {}

    fn block_start(&mut self) {}

    fn block_end(&mut self) {}

    fn if_start(&mut self, condition: Val) {
        self.if_start_impl(condition);
    }

    fn else_if_start(&mut self) {
        let func = self.func;
        self.ctx.module.fn_else_if_start(func);
    }

    fn else_if_cond(&mut self, condition: Val) {
        let func = self.func;
        self.ctx.module.fn_else_if_cond(func, condition.id);
    }

    fn else_start(&mut self) {
        let func = self.func;
        self.ctx.module.fn_else_start(func);
    }

    fn end_if(&mut self) {
        self.end_if_impl();
    }

    fn discard_always(&mut self) {
        let yes = self.bool_const(true);
        self.if_start_impl(yes);
        self.discard_impl();
        self.end_if_impl();
    }

    fn discard(&mut self) {
        self.discard_impl();
    }

    fn return_outputs(&mut self, colour: Val, depth: Option<Val>) {
        let colour_ptr = self.ctx.frag_out_colour;
        self.store(colour_ptr, colour);
        if let Some(d) = depth {
            let depth_ptr = self.ctx.frag_out_depth;
            self.store(depth_ptr, d);
        }
        self.emit_raw(op::RETURN, &[]);
        self.ctx.module.function_mut(self.func).terminated = true;
    }

    fn logic_op(&self) -> u8 {
        self.ctx.logic_op
    }

    fn dual_source(&self) -> bool {
        self.ctx.frag_secondary != 0
    }

    fn declare_dual(&mut self) {}

    fn store_secondary(&mut self, value: Val) {
        let secondary = self.ctx.frag_secondary;
        self.store(secondary, value);
    }

    fn logic_previous(&mut self) -> Val {
        self.logic_previous_impl()
    }

    fn logic_xor(&mut self, a: Val, b: Val) -> Val {
        self.binary_result(op::BITWISE_XOR, a, b)
    }

    fn abs(&mut self, x: Val) -> Val {
        self.ext_inst_impl(glsl::F_ABS, x.ty, &[x.id])
    }

    fn utility_pow(&mut self, x: Val, exponent: Val) -> Val {
        self.ext_inst_impl(glsl::POW, x.ty, &[x.id, exponent.id])
    }

    fn utility_load(&mut self, binding: u8, at: Val, sample: Option<Val>) -> Val {
        let ms = sample.is_some();
        let image_ty = if ms {
            self.ctx.ms_image_ty
        } else {
            self.ctx.image_ty
        };
        let image_var = self.ctx.map_image[usize::from(binding)];
        let image = self.emit_result(op::LOAD, image_ty, &[image_var]);
        let mask = if ms { 64 } else { 2 };
        let index = match sample {
            Some(v) => v,
            None => self.i32_const(0),
        };
        let t = ty(Kind::F32, 4);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::IMAGE_FETCH, result_ty, &[image, at.id, mask, index.id]);
        mk(t, id)
    }

    fn utility_sample(&mut self, binding: u8, uv: Val, explicit: bool) -> Val {
        if explicit {
            return self.sample_level(binding, false, uv);
        }
        let sampled = self.sampled_image_for(binding, false, false);
        let t = ty(Kind::F32, 4);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::IMAGE_SAMPLE_IMPLICIT_LOD, result_ty, &[sampled, uv.id]);
        mk(t, id)
    }

    fn utility_gather(&mut self, binding: u8, uv: Val, channel: u8) -> Val {
        let sampled = self.sampled_image_for(binding, false, false);
        let channel = self.i32_const(i32::from(channel));
        let t = ty(Kind::F32, 4);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::IMAGE_GATHER, result_ty, &[sampled, uv.id, channel.id]);
        mk(t, id)
    }

    fn present_height(&mut self) -> Val {
        let image_var = self.ctx.map_image[0];
        let size = self.query_image_size(image_var);
        let y = self.trait_component(size, 'y');
        self.float_to_u32_impl(y)
    }

    fn utility_dimensions(&mut self, binding: u8, msaa: bool) -> Val {
        let t = ty(Kind::U32, 2);
        self.ctx.module.add_capability(Capability::ImageQuery);
        let image_ty = if msaa {
            self.ctx.ms_image_ty
        } else {
            self.ctx.image_ty
        };
        let image_var = self.ctx.map_image[usize::from(binding)];
        let image = self.emit_result(op::LOAD, image_ty, &[image_var]);
        let result_ty = self.type_id(t);
        let id = if msaa {
            self.emit_result(op::IMAGE_QUERY_SIZE, result_ty, &[image])
        } else {
            let zero = self.i32_const(0);
            self.emit_result(op::IMAGE_QUERY_SIZE_LOD, result_ty, &[image, zero.id])
        };
        mk(t, id)
    }

    fn utility_samples(&mut self) -> Val {
        let t = ty(Kind::U32, 1);
        let ms_ty = self.ctx.ms_image_ty;
        let image_var = self.ctx.map_image[0];
        let image = self.emit_result(op::LOAD, ms_ty, &[image_var]);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::IMAGE_QUERY_SAMPLES, result_ty, &[image]);
        mk(t, id)
    }

    fn copy_depth(&mut self, at: Val) -> Val {
        let loaded = self.utility_load(1, at, None);
        let value = self.component_at_impl(loaded, 0);
        let fifteen = self.f32_const(16777215.0);
        let scaled = self.mul_impl(value, fifteen);
        let rounded = self.round_impl(scaled);
        let converted = self.float_to_u32_impl(rounded);
        let z = converted; // helper only; let binding is transparent
        let mask = self.u32_const(255);
        let sixteen = self.u32_const(16);
        let r = self.shr_impl(z.clone(), sixteen);
        let eight = self.u32_const(8);
        let g_shifted = self.shr_impl(z.clone(), eight);
        let g = self.bit_and_impl(g_shifted, mask.clone());
        let b = self.bit_and_impl(z, mask.clone());
        self.flatten_parts(ty(Kind::U32, 4), &[r, g, b, mask])
    }

    fn copy_signed_min(&mut self, x: Val, y: Val) -> Val {
        let xs = self.cast_u32_to_i32_impl(x);
        let ys = self.cast_u32_to_i32_impl(y);
        let m = self.min_impl(xs, ys);
        self.cast_s32_to_u32_impl(m)
    }

    fn utility_constant(&mut self, index: u32, name: &str, default: UtilityDefault) -> Val {
        let t = match default {
            UtilityDefault::Bool(_) => ty(Kind::Boolean, 1),
            UtilityDefault::U32(_) => ty(Kind::U32, 1),
        };
        let id = match default {
            UtilityDefault::Bool(value) => self.ctx.module.specialization_bool(index, name, value),
            UtilityDefault::U32(value) => self.ctx.module.specialization_u32(index, name, value),
        };
        mk(t, id)
    }

    fn gamma_bitcast(&mut self, bits: Val) -> Val {
        let t = ty(Kind::F32, bits.ty.width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::BITCAST, result_ty, &[bits.id]);
        mk(t, id)
    }

    fn float_bits(&mut self, value: Val) -> Val {
        let t = ty(Kind::U32, value.ty.width);
        let result_ty = self.type_id(t);
        let id = self.emit_result(op::BITCAST, result_ty, &[value.id]);
        mk(t, id)
    }

    fn utility_vertex_output(&mut self, position: Val, uv: Option<Val>) {
        let pos = self.ctx.vertex_out_position;
        self.store(pos, position);
        if let Some(coord) = uv {
            let coord_ptr = self.ctx.vertex_out_stq[0];
            self.store(coord_ptr, coord);
        }
    }

    fn loop_begin(&mut self, counter: &Var, _name: &str, limit: Val) -> LoopToken {
        // The counter is the caller's (Zig `UtilityLoop.begin`): it is the one the loop increments.
        let header = self.ctx.module.new_id();
        let next = self.ctx.module.new_id();
        let merge = self.ctx.module.new_id();
        let body = self.ctx.module.new_id();
        let func = self.func;
        self.ctx.module.function_mut(func).branch(header);
        self.ctx.module.function_mut(func).start_block(header);
        let loaded = self.load_var_impl(counter);
        let condition = self.cmp_impl("<", loaded, limit);
        self.ctx.module.function_mut(func).loop_merge(merge, next);
        self.ctx
            .module
            .function_mut(func)
            .branch_conditional(condition.id, body, merge);
        self.ctx.module.function_mut(func).start_block(body);
        LoopToken {
            header,
            next,
            merge,
        }
    }

    fn loop_increment_begin(&mut self, token: &LoopToken) {
        let func = self.func;
        self.ctx.module.function_mut(func).branch(token.next);
        self.ctx.module.function_mut(func).start_block(token.next);
    }

    fn loop_increment_end(&mut self, token: &LoopToken) {
        let func = self.func;
        self.ctx.module.function_mut(func).branch(token.header);
        self.ctx.module.function_mut(func).start_block(token.merge);
    }
}

impl<'a> SpirvEmitter<'a> {
    fn discard_impl(&mut self) {
        self.emit_raw(op::KILL, &[]);
        self.ctx.module.function_mut(self.func).terminated = true;
    }
}

fn new_helper(ctx: &mut SpvContext, result_t: Ty, params: &[Ty]) -> (usize, Vec<Id>) {
    let result_ty = spv_type_id(&mut ctx.module, result_t);
    new_helper_with_type(ctx, result_ty, params)
}

fn new_helper_with_type(ctx: &mut SpvContext, result_ty: Id, params: &[Ty]) -> (usize, Vec<Id>) {
    let mut param_tys = Vec::with_capacity(params.len());
    for t in params {
        param_tys.push(spv_type_id(&mut ctx.module, *t));
    }
    let func = ctx.module.create_function(result_ty, &param_tys);
    let ids = ctx
        .module
        .function(func)
        .params
        .iter()
        .map(|p| p.id)
        .collect();
    (func, ids)
}

fn gen_coordinate(ctx: &mut SpvContext) -> Id {
    let stq_t = ty(Kind::F32, 3);
    let size_t = ty(Kind::F32, 2);
    let (func, params) = new_helper_with_type(ctx, ctx.gen_coord_ty, &[stq_t, size_t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let stq = mk(stq_t, params[0]);
    let size = mk(size_t, params[1]);
    let texels = em.regular_texels_impl(stq, size);
    let c128 = em.f32_const(128.0);
    let scaled = em.mul_impl(texels.clone(), c128);
    let floored = em.floor_impl(scaled);
    let ints = em.cast_to_i32_impl(floored);
    let st = em.coord24_impl(ints);
    let dx = em.dpdx_impl(texels.clone());
    let dy = em.dpdy_impl(texels);
    let result_ty = em.ctx.gen_coord_ty;
    let result = em.emit_result(op::COMPOSITE_CONSTRUCT, result_ty, &[st.id, dx.id, dy.id]);
    em.emit_raw(op::RETURN_VALUE, &[result]);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_wrap_axis(ctx: &mut SpvContext) -> Id {
    let i32t = ty(Kind::I32, 1);
    let u32t = ty(Kind::U32, 1);
    let (func, params) = new_helper(ctx, i32t, &[i32t, u32t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let v = mk(i32t, params[0]);
    let mode = mk(u32t, params[1]);
    let c65536 = em.i32_const(65536);
    let shift = em.shr_impl(c65536, mode.clone());
    let one = em.i32_const(1);
    let mask = em.sub_impl(shift, one);
    let masked = em.bit_and_impl(v.clone(), mask);
    let six_u = em.u32_const(6);
    let is_six = em.cmp_impl("==", mode.clone(), six_u);
    let zero_i = em.i32_const(0);
    let not_six = em.select_impl(masked, zero_i, is_six);
    let zero_u = em.u32_const(0);
    let is_zero = em.cmp_impl("==", mode, zero_u);
    let result = em.select_impl(not_six, v, is_zero);
    em.ctx.module.function_mut(func).return_value(result.id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_swizzle(ctx: &mut SpvContext) -> Id {
    let vec4i = ty(Kind::I32, 4);
    let u32t = ty(Kind::U32, 1);
    let (func, params) = new_helper(ctx, vec4i, &[vec4i, u32t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let c = mk(vec4i, params[0]);
    let swap = mk(u32t, params[1]);
    let three = em.u32_const(3);
    let idx0 = em.bit_and_impl(swap.clone(), three.clone());
    let shift2 = em.u32_const(2);
    let s2 = em.shr_impl(swap.clone(), shift2);
    let idx1 = em.bit_and_impl(s2, three.clone());
    let shift4 = em.u32_const(4);
    let s4 = em.shr_impl(swap.clone(), shift4);
    let idx2 = em.bit_and_impl(s4, three);
    let shift6 = em.u32_const(6);
    let idx3 = em.shr_impl(swap, shift6);
    let p0 = em.dynamic_extract(c.clone(), idx0.id);
    let p1 = em.dynamic_extract(c.clone(), idx1.id);
    let p2 = em.dynamic_extract(c.clone(), idx2.id);
    let p3 = em.dynamic_extract(c, idx3.id);
    let result = em.flatten_parts(vec4i, &[p0, p1, p2, p3]);
    em.ctx.module.function_mut(func).return_value(result.id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_konst(ctx: &mut SpvContext) -> Id {
    let u32t = ty(Kind::U32, 1);
    let i32t = ty(Kind::I32, 1);
    let vec4i = ty(Kind::I32, 4);
    let (func, params) = new_helper(ctx, i32t, &[u32t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let k = mk(u32t, params[0]);
    let zero_i = em.i32_const(0);
    let result = em.declare_var_impl("result", i32t, Some(zero_i));
    let sixteen_u = em.u32_const(16);
    let ge16 = em.cmp_impl(">=", k.clone(), sixteen_u);
    em.if_start_impl(ge16);
    let three = em.u32_const(3);
    let index = em.bit_and_impl(k.clone(), three);
    let constants = em.uniform_array_elem(1, vec4i, index.id);
    let sixteen = em.u32_const(16);
    let k_minus = em.sub_impl(k.clone(), sixteen);
    let two = em.u32_const(2);
    let component_index = em.shr_impl(k_minus, two);
    let value = em.dynamic_extract(constants, component_index.id);
    em.assign_var(&result, value);
    em.else_if_start_impl();
    let eight = em.u32_const(8);
    let ge8 = em.cmp_impl(">=", k.clone(), eight);
    em.else_if_cond_impl(ge8);
    let zero2 = em.i32_const(0);
    em.assign_var(&result, zero2);
    em.else_start_impl();
    let low_parts = [
        em.i32_const(255),
        em.i32_const(223),
        em.i32_const(191),
        em.i32_const(159),
    ];
    let low = em.flatten_parts(vec4i, &low_parts);
    let high_parts = [
        em.i32_const(128),
        em.i32_const(96),
        em.i32_const(64),
        em.i32_const(32),
    ];
    let high = em.flatten_parts(vec4i, &high_parts);
    let four = em.u32_const(4);
    let high_half = em.cmp_impl(">=", k.clone(), four);
    let selected = em.select_impl(low, high, high_half);
    let smask = em.u32_const(3);
    let small_index = em.bit_and_impl(k, smask);
    let small = em.dynamic_extract(selected, small_index.id);
    em.assign_var(&result, small);
    em.end_if_impl();
    let loaded = em.load_var_impl(&result);
    em.ctx.module.function_mut(func).return_value(loaded.id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_constant_colour(ctx: &mut SpvContext) -> Id {
    let u32t = ty(Kind::U32, 1);
    let vec3i = ty(Kind::I32, 3);
    let vec4i = ty(Kind::I32, 4);
    let (func, params) = new_helper(ctx, vec3i, &[u32t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let k = mk(u32t, params[0]);
    let zero_i = em.i32_const(0);
    let z = em.vec_splat_impl(Kind::I32, 3, zero_i);
    let result = em.declare_var_impl("result", vec3i, Some(z));
    let twelve = em.u32_const(12);
    let sixteen = em.u32_const(16);
    let at_least_twelve = em.cmp_impl(">=", k.clone(), twelve.clone());
    let below_sixteen = em.cmp_impl("<", k.clone(), sixteen);
    let cond = em.logical_impl("&&", at_least_twelve, below_sixteen);
    em.if_start_impl(cond);
    let twelve2 = em.u32_const(12);
    let index = em.sub_impl(k.clone(), twelve2);
    let constants = em.uniform_array_elem(1, vec4i, index.id);
    let rgb = em.swizzle_impl(constants, "rgb");
    em.assign_var(&result, rgb);
    em.else_start_impl();
    let gen_konst_id = em.ctx.gen_konst;
    let scalar = em.call_helper(gen_konst_id, ty(Kind::I32, 1), &[k]);
    let splat = em.vec_splat_impl(Kind::I32, 3, scalar);
    em.assign_var(&result, splat);
    em.end_if_impl();
    let loaded = em.load_var_impl(&result);
    em.ctx.module.function_mut(func).return_value(loaded.id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_alpha_compare(ctx: &mut SpvContext) -> Id {
    let i32t = ty(Kind::I32, 1);
    let u32t = ty(Kind::U32, 1);
    let bool_t = ty(Kind::Boolean, 1);
    let (func, params) = new_helper(ctx, bool_t, &[i32t, i32t, u32t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let a = mk(i32t, params[0]);
    let ref_value = mk(i32t, params[1]);
    let op = mk(u32t, params[2]);
    let equal = em.cmp_impl("==", a.clone(), ref_value.clone());
    let four = em.u32_const(4);
    let two = em.u32_const(2);
    let inner = em.select_impl(four, two, equal);
    let less = em.cmp_impl("<", a, ref_value);
    let one = em.u32_const(1);
    let relation = em.select_impl(inner, one, less);
    let masked = em.bit_and_impl(op, relation);
    let zero = em.u32_const(0);
    let result = em.cmp_impl("!=", masked, zero);
    em.ctx.module.function_mut(func).return_value(result.id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_combine(ctx: &mut SpvContext) -> Id {
    let vec4i = ty(Kind::I32, 4);
    let vec3i = ty(Kind::I32, 3);
    let u32t = ty(Kind::U32, 1);
    let (func, params) = new_helper(ctx, vec4i, &[vec4i, vec4i, vec4i, vec4i, u32t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let a = mk(vec4i, params[0]);
    let b = mk(vec4i, params[1]);
    let c = mk(vec4i, params[2]);
    let d = mk(vec4i, params[3]);
    let op = mk(u32t, params[4]);
    let three = em.u32_const(3);
    let shift16 = em.u32_const(16);
    let op_shift16 = em.shr_impl(op.clone(), shift16);
    let bias = em.bit_and_impl(op_shift16, three.clone());
    let sub_mask = em.u32_const(0x40000);
    let subtract_bits = em.bit_and_impl(op.clone(), sub_mask);
    let zero_u = em.u32_const(0);
    let subtract = em.cmp_impl("!=", subtract_bits, zero_u);
    let shift20 = em.u32_const(20);
    let op_shift20 = em.shr_impl(op.clone(), shift20);
    let scale = em.bit_and_impl(op_shift20, three.clone());
    let zero_i = em.i32_const(0);
    let zero_vec = em.vec_splat_impl(Kind::I32, 4, zero_i);
    let value_var = em.declare_var_impl("value", vec4i, Some(zero_vec.clone()));
    let bias_three = em.cmp_impl("==", bias.clone(), three);
    em.if_start_impl(bias_three);
    let gt = em.cmp_impl(">", a.clone(), b.clone());
    let eq = em.cmp_impl("==", a.clone(), b.clone());
    let base_test = em.select_impl(gt, eq, subtract.clone());
    let zero1 = em.i32_const(0);
    let c256 = em.i32_const(256);
    let one_scale = em.u32_const(1);
    let scale_ge1 = em.cmp_impl(">=", scale.clone(), one_scale);
    let weight_low = em.select_impl(zero1, c256, scale_ge1);
    let zero2 = em.i32_const(0);
    let c65536 = em.i32_const(65536);
    let two_u = em.u32_const(2);
    let scale_eq2 = em.cmp_impl("==", scale.clone(), two_u);
    let weight_high = em.select_impl(zero2, c65536, scale_eq2);
    let one_i = em.i32_const(1);
    let weights = em.flatten_parts(vec3i, &[one_i, weight_low, weight_high]);
    let a_rgb = em.swizzle_impl(a.clone(), "rgb");
    let x = em.dot_impl(a_rgb, weights.clone());
    let b_rgb = em.swizzle_impl(b.clone(), "rgb");
    let y = em.dot_impl(b_rgb, weights);
    let xgt = em.cmp_impl(">", x.clone(), y.clone());
    let xeq = em.cmp_impl("==", x, y);
    let packed_scalar = em.select_impl(xgt, xeq, subtract.clone());
    let packed_vec = em.vec_splat_impl(Kind::Boolean, 4, packed_scalar);
    let three_u = em.u32_const(3);
    let not_scale_three = em.cmp_impl("!=", scale.clone(), three_u);
    let test_vec = em.select_impl(base_test, packed_vec, not_scale_three);
    let selected = em.select_impl(zero_vec.clone(), c.clone(), test_vec);
    let sum = em.add_impl(d.clone(), selected);
    em.assign_var(&value_var, sum);
    em.else_start_impl();
    let seven = em.u32_const(7);
    let seven_vec = em.vec_splat_impl(Kind::U32, 4, seven);
    let c_shift = em.shr_impl(c.clone(), seven_vec);
    let factor = em.add_impl(c.clone(), c_shift);
    let c256_val = em.i32_const(256);
    let c256_vec = em.vec_splat_impl(Kind::I32, 4, c256_val);
    let a_term_left = em.sub_impl(c256_vec, factor.clone());
    let a_term = em.mul_impl(a, a_term_left);
    let b_term = em.mul_impl(b, factor);
    let t = em.add_impl(a_term, b_term);
    let off0 = em.i32_const(0);
    let off1 = em.i32_const(128);
    let off2 = em.i32_const(-128);
    let off3 = em.i32_const(0);
    let offsets = em.flatten_parts(vec4i, &[off0, off1, off2, off3]);
    let offset = em.dynamic_extract(offsets, bias.id);
    let three2 = em.u32_const(3);
    let scale_three = em.cmp_impl("==", scale.clone(), three2);
    let zero3 = em.u32_const(0);
    let shift_scalar = em.select_impl(scale.clone(), zero3, scale_three.clone());
    let shift_vec = em.vec_splat_impl(Kind::U32, 4, shift_scalar);
    let c128 = em.i32_const(128);
    let c127 = em.i32_const(127);
    let rounding_inner = em.select_impl(c128, c127, subtract.clone());
    let zero4 = em.i32_const(0);
    let rounding = em.select_impl(rounding_inner, zero4, scale_three.clone());
    let shifted_t = em.shl_impl(t, shift_vec.clone());
    let rounding_vec = em.vec_splat_impl(Kind::I32, 4, rounding);
    let term_sum = em.add_impl(shifted_t, rounding_vec);
    let eight_u = em.u32_const(8);
    let eight_vec = em.vec_splat_impl(Kind::U32, 4, eight_u);
    let term = em.shr_impl(term_sum, eight_vec);
    let offset_vec = em.vec_splat_impl(Kind::I32, 4, offset);
    let d_plus_offset = em.add_impl(d, offset_vec);
    let d_shifted = em.shl_impl(d_plus_offset, shift_vec);
    let negative_term = em.sub_impl(zero_vec.clone(), term.clone());
    let chosen_term = em.select_impl(term, negative_term, subtract.clone());
    let combined = em.add_impl(d_shifted, chosen_term);
    let zero5 = em.u32_const(0);
    let one5 = em.u32_const(1);
    let final_shift_scalar = em.select_impl(zero5, one5, scale_three);
    let final_shift = em.vec_splat_impl(Kind::U32, 4, final_shift_scalar);
    let final_value = em.shr_impl(combined, final_shift);
    em.assign_var(&value_var, final_value);
    em.end_if_impl();
    let value = em.load_var_impl(&value_var);
    let zero6 = em.i32_const(0);
    let zero6_vec = em.vec_splat_impl(Kind::I32, 4, zero6);
    let c255 = em.i32_const(255);
    let c255_vec = em.vec_splat_impl(Kind::I32, 4, c255);
    let clamped = em.clamp_impl(value.clone(), zero6_vec, c255_vec);
    let c_minus1024 = em.i32_const(-1024);
    let c_minus1024_vec = em.vec_splat_impl(Kind::I32, 4, c_minus1024);
    let c1023 = em.i32_const(1023);
    let c1023_vec = em.vec_splat_impl(Kind::I32, 4, c1023);
    let unclamped = em.clamp_impl(value, c_minus1024_vec, c1023_vec);
    let mask_80000 = em.u32_const(0x80000);
    let op_mask = em.bit_and_impl(op, mask_80000);
    let zero7 = em.u32_const(0);
    let clamp_cond = em.cmp_impl("!=", op_mask, zero7);
    let result = em.select_impl(unclamped, clamped, clamp_cond);
    em.ctx.module.function_mut(func).return_value(result.id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_stage_coord(ctx: &mut SpvContext) -> Id {
    let u32t = ty(Kind::U32, 1);
    let i32t = ty(Kind::I32, 1);
    let vec2i = ty(Kind::I32, 2);
    let vec3i = ty(Kind::I32, 3);
    let vec4i = ty(Kind::I32, 4);
    let vec3u = ty(Kind::U32, 3);
    let (func, params) = new_helper(ctx, vec2i, &[u32t, vec2i, vec2i, vec3i]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let word = mk(u32t, params[0]);
    let base = mk(vec2i, params[1]);
    let previous = mk(vec2i, params[2]);
    let sample = mk(vec3i, params[3]);
    let shift4 = em.u32_const(4);
    let w_s4 = em.shr_impl(word.clone(), shift4);
    let seven = em.u32_const(7);
    let mode_x = em.bit_and_impl(w_s4, seven.clone());
    let shift7 = em.u32_const(7);
    let w_s7 = em.shr_impl(word.clone(), shift7);
    let mode_y = em.bit_and_impl(w_s7, seven);
    let base_x = em.trait_component(base.clone(), 'x');
    let base_y = em.trait_component(base.clone(), 'y');
    let wrap_axis = em.ctx.gen_wrap_axis;
    let wrapped_x = em.call_helper(wrap_axis, i32t, &[base_x, mode_x]);
    let wrapped_y = em.call_helper(wrap_axis, i32t, &[base_y, mode_y]);
    let coord_init = em.flatten_parts(vec2i, &[wrapped_x, wrapped_y]);
    let coord_var = em.declare_var_impl("coord", vec2i, Some(coord_init));
    let shift11 = em.u32_const(11);
    let w_s11 = em.shr_impl(word.clone(), shift11);
    let three = em.u32_const(3);
    let matrix = em.bit_and_impl(w_s11, three);
    let zero = em.u32_const(0);
    let matrix_nonzero = em.cmp_impl("!=", matrix.clone(), zero);
    em.if_start_impl(matrix_nonzero);
    let shift18 = em.u32_const(18);
    let w_s18 = em.shr_impl(word.clone(), shift18);
    let three2 = em.u32_const(3);
    let fmt = em.bit_and_impl(w_s18, three2);
    let mask0 = em.i32_const(255);
    let mask1 = em.i32_const(31);
    let mask2 = em.i32_const(15);
    let mask3 = em.i32_const(7);
    let masks = em.flatten_parts(vec4i, &[mask0, mask1, mask2, mask3]);
    let mask = em.dynamic_extract(masks, fmt.id);
    let one_i = em.i32_const(1);
    let minus128 = em.i32_const(-128);
    let fmt_zero_v = em.u32_const(0);
    let fmt_zero = em.cmp_impl("==", fmt.clone(), fmt_zero_v);
    let bias = em.select_impl(one_i, minus128, fmt_zero);
    let shift20 = em.u32_const(20);
    let w_s20 = em.shr_impl(word.clone(), shift20);
    let w_s20_vec = em.vec_splat_impl(Kind::U32, 3, w_s20);
    let f1 = em.u32_const(1);
    let f2 = em.u32_const(2);
    let f4 = em.u32_const(4);
    let flags_mask = em.flatten_parts(vec3u, &[f1, f2, f4]);
    let flags = em.bit_and_impl(w_s20_vec, flags_mask);
    let zero_u = em.u32_const(0);
    let zero3u = em.vec_splat_impl(Kind::U32, 3, zero_u);
    let flags_nonzero = em.cmp_impl("!=", flags, zero3u);
    let mask_vec = em.vec_splat_impl(Kind::I32, 3, mask);
    let sample_masked = em.bit_and_impl(sample, mask_vec);
    let zero3i = em.i32_const(0);
    let zero3i_vec = em.vec_splat_impl(Kind::I32, 3, zero3i);
    let bias_vec = em.vec_splat_impl(Kind::I32, 3, bias);
    let bias_vec = em.select_impl(zero3i_vec, bias_vec, flags_nonzero);
    let ind = em.add_impl(sample_masked, bias_vec);
    let one_u = em.u32_const(1);
    let matrix_minus = em.sub_impl(matrix, one_u);
    let two_u = em.u32_const(2);
    let row = em.mul_impl(matrix_minus, two_u);
    let s = em.uniform_array_elem(2, vec4i, row.id);
    let shift13 = em.u32_const(13);
    let w_s13 = em.shr_impl(word.clone(), shift13);
    let three3 = em.u32_const(3);
    let kind = em.bit_and_impl(w_s13, three3);
    let zero_delta = em.i32_const(0);
    let zero_delta_vec = em.vec_splat_impl(Kind::I32, 2, zero_delta);
    let delta_var = em.declare_var_impl("delta", vec2i, Some(zero_delta_vec));
    let zero_kind = em.u32_const(0);
    let kind_zero = em.cmp_impl("==", kind.clone(), zero_kind);
    em.if_start_impl(kind_zero);
    let s_xyz = em.swizzle_impl(s.clone(), "xyz");
    let s_dot = em.dot_impl(s_xyz, ind.clone());
    let one_row = em.u32_const(1);
    let next_row = em.add_impl(row, one_row);
    let next_matrix = em.uniform_array_elem(2, vec4i, next_row.id);
    let t_xyz = em.swizzle_impl(next_matrix, "xyz");
    let t_dot = em.dot_impl(t_xyz, ind.clone());
    let raw_delta = em.flatten_parts(vec2i, &[s_dot, t_dot]);
    let three_shift = em.u32_const(3);
    let shift_vec = em.vec_splat_impl(Kind::U32, 2, three_shift);
    let shifted_delta = em.shr_impl(raw_delta, shift_vec);
    em.assign_var(&delta_var, shifted_delta);
    em.else_start_impl();
    let one_u_kind = em.u32_const(1);
    let component_index = em.sub_impl(kind, one_u_kind);
    let selected_component = em.dynamic_extract(ind, component_index.id);
    let scaled = em.mul_impl(base, selected_component);
    let eight_shift = em.u32_const(8);
    let shift8_vec = em.vec_splat_impl(Kind::U32, 2, eight_shift);
    let scaled_delta = em.shr_impl(scaled, shift8_vec);
    em.assign_var(&delta_var, scaled_delta);
    em.end_if_impl();
    let s_w = em.trait_component(s, 'w');
    let zero_i_s = em.i32_const(0);
    let sw_neg = em.cmp_impl("<", s_w.clone(), zero_i_s);
    em.if_start_impl(sw_neg);
    let neg_sw = em.negated_as_u32_impl(s_w.clone());
    let negative_shift = em.vec_splat_impl(Kind::U32, 2, neg_sw);
    let delta_loaded = em.load_var_impl(&delta_var);
    let neg_shifted = em.shr_impl(delta_loaded, negative_shift);
    em.add_assign(&coord_var, neg_shifted);
    em.else_if_start_impl();
    let c24 = em.i32_const(24);
    let sw_lt24 = em.cmp_impl("<", s_w.clone(), c24);
    em.else_if_cond_impl(sw_lt24);
    let pos_sw = em.cast_s32_to_u32_impl(s_w);
    let positive_shift = em.vec_splat_impl(Kind::U32, 2, pos_sw);
    let delta_loaded = em.load_var_impl(&delta_var);
    let pos_shifted = em.shl_impl(delta_loaded, positive_shift);
    em.add_assign(&coord_var, pos_shifted);
    em.end_if_impl();
    em.end_if_impl();
    let mask1024 = em.u32_const(1024);
    let word_masked = em.bit_and_impl(word, mask1024);
    let zero_u2 = em.u32_const(0);
    let add_prev = em.cmp_impl("!=", word_masked, zero_u2);
    em.if_start_impl(add_prev);
    em.add_assign(&coord_var, previous);
    em.end_if_impl();
    let loaded_coord = em.load_var_impl(&coord_var);
    let result = em.coord24_impl(loaded_coord);
    em.ctx.module.function_mut(func).return_value(result.id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_fogged(ctx: &mut SpvContext) -> Id {
    let vec4i = ty(Kind::I32, 4);
    let i32t = ty(Kind::I32, 1);
    let u32t = ty(Kind::U32, 1);
    let f32t = ty(Kind::F32, 1);
    let (func, params) = new_helper(ctx, vec4i, &[vec4i, i32t, u32t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let pixel = mk(vec4i, params[0]);
    let z = mk(i32t, params[1]);
    let mode = mk(u32t, params[2]);
    let seven = em.u32_const(7);
    let kind = em.bit_and_impl(mode.clone(), seven);
    let result_var = em.declare_var_impl("result", vec4i, Some(pixel.clone()));
    let zero_u = em.u32_const(0);
    let kind_nonzero = em.cmp_impl("!=", kind.clone(), zero_u);
    em.if_start_impl(kind_nonzero);
    let fog_params = em.uniform_member(6, ty(Kind::F32, 4));
    let fog_a_comp = em.trait_component(fog_params.clone(), 'x');
    let fog_a = em.zero_nan_impl(fog_a_comp);
    let fog_c_comp = em.trait_component(fog_params, 'y');
    let fog_c = em.zero_nan_impl(fog_c_comp);
    let one_f = em.f32_const(1.0);
    let eye_z_var = em.declare_var_impl("eye_z", f32t, Some(one_f));
    let eight = em.u32_const(8);
    let mode_mask = em.bit_and_impl(mode.clone(), eight);
    let zero_u2 = em.u32_const(0);
    let ortho = em.cmp_impl("!=", mode_mask, zero_u2);
    em.if_start_impl(ortho);
    let z_f = em.cast_to_f32_impl(z.clone());
    let fa_z = em.mul_impl(fog_a.clone(), z_f);
    let c16777215 = em.f32_const(16777215.0);
    let eye = em.div_impl(fa_z, c16777215);
    em.assign_var(&eye_z_var, eye);
    em.else_start_impl();
    let fog_z = em.uniform_member(7, vec4i);
    let fog_z_x = em.trait_component(fog_z.clone(), 'x');
    let fog_z_y = em.trait_component(fog_z, 'y');
    let z_shift = em.cast_s32_to_u32_impl(fog_z_y);
    let z_shifted = em.shr_impl(z, z_shift);
    let denominator = em.sub_impl(fog_z_x, z_shifted);
    let zero_i = em.i32_const(0);
    let denom_nonzero = em.cmp_impl("!=", denominator.clone(), zero_i);
    em.if_start_impl(denom_nonzero);
    let c16777215b = em.f32_const(16777215.0);
    let numerator = em.mul_impl(fog_a, c16777215b);
    let denom_f = em.cast_to_f32_impl(denominator);
    let eye_b = em.div_impl(numerator, denom_f);
    em.assign_var(&eye_z_var, eye_b);
    em.end_if_impl();
    em.end_if_impl();
    let eye_z = em.load_var_impl(&eye_z_var);
    let diff = em.sub_impl(eye_z, fog_c);
    let diff_zero = em.zero_nan_impl(diff);
    let zero_f = em.f32_const(0.0);
    let one_f2 = em.f32_const(1.0);
    let f_val = em.clamp_impl(diff_zero, zero_f, one_f2);
    let one_f3 = em.f32_const(1.0);
    let minus_eight = em.f32_const(-8.0);
    let m8_f = em.mul_impl(minus_eight.clone(), f_val.clone());
    let exp4 = em.exp2_impl(m8_f);
    let amount4 = em.sub_impl(one_f3.clone(), exp4);
    let m8_f2 = em.mul_impl(minus_eight.clone(), f_val.clone());
    let m8_f2_sq = em.mul_impl(m8_f2, f_val.clone());
    let exp5 = em.exp2_impl(m8_f2_sq);
    let amount5 = em.sub_impl(one_f3.clone(), exp5);
    let one_minus = em.sub_impl(one_f3.clone(), f_val.clone());
    let m8_om_pre = em.mul_impl(minus_eight.clone(), one_minus.clone());
    let amount6 = em.exp2_impl(m8_om_pre);
    let m8_om = em.mul_impl(minus_eight, one_minus.clone());
    let m8_om_sq = em.mul_impl(m8_om, one_minus);
    let amount7 = em.exp2_impl(m8_om_sq);
    let mut amount = f_val;
    let four = em.u32_const(4);
    let kind4 = em.cmp_impl("==", kind.clone(), four);
    amount = em.select_impl(amount, amount4, kind4);
    let five = em.u32_const(5);
    let kind5 = em.cmp_impl("==", kind.clone(), five);
    amount = em.select_impl(amount, amount5, kind5);
    let six = em.u32_const(6);
    let kind6 = em.cmp_impl("==", kind.clone(), six);
    amount = em.select_impl(amount, amount6, kind6);
    let seven_v = em.u32_const(7);
    let kind7 = em.cmp_impl("==", kind, seven_v);
    amount = em.select_impl(amount, amount7, kind7);
    let amount_zero = em.zero_nan_impl(amount);
    let c256 = em.f32_const(256.0);
    let scaled = em.mul_impl(c256, amount_zero);
    let floored = em.floor_impl(scaled);
    let factor = em.cast_to_i32_impl(floored);
    let pixel_rgb = em.swizzle_impl(pixel.clone(), "rgb");
    let c256_i = em.i32_const(256);
    let weight = em.sub_impl(c256_i, factor.clone());
    let pixel_term = em.mul_impl(pixel_rgb, weight);
    let fog_colour = em.uniform_member(8, vec4i);
    let fog_rgb = em.swizzle_impl(fog_colour, "rgb");
    let fog_term = em.mul_impl(fog_rgb, factor);
    let blended = em.add_impl(pixel_term, fog_term);
    let eight_shift = em.u32_const(8);
    let shift_vec = em.vec_splat_impl(Kind::U32, 3, eight_shift);
    let shifted = em.shr_impl(blended, shift_vec);
    let alpha = em.trait_component(pixel, 'a');
    let output = em.flatten_parts(vec4i, &[shifted, alpha]);
    em.assign_var(&result_var, output);
    em.end_if_impl();
    let loaded = em.load_var_impl(&result_var);
    em.ctx.module.function_mut(func).return_value(loaded.id);
    em.ctx.module.finish_function(func);
    func_id
}

// Match the fixed-point normalization and thresholds in shader/lod.wgsl.
fn gen_lod16(ctx: &mut SpvContext) -> Id {
    let vec2f = ty(Kind::F32, 2);
    let f32t = ty(Kind::F32, 1);
    let i32t = ty(Kind::I32, 1);
    let u32t = ty(Kind::U32, 1);
    let (func, params) = new_helper(ctx, i32t, &[vec2f, vec2f, vec2f, f32t, i32t, u32t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let dx = em.ext_inst_impl(glsl::F_ABS, vec2f, &[params[0]]);
    let dy = em.ext_inst_impl(glsl::F_ABS, vec2f, &[params[1]]);
    let divisor = mk(vec2f, params[2]);
    let scale = mk(f32t, params[3]);
    let bias = mk(i32t, params[4]);
    let mode = mk(u32t, params[5]);
    let max_d = em.max_impl(dx, dy);
    let d = em.div_impl(max_d, divisor);
    let dx_c = em.trait_component(d.clone(), 'x');
    let dy_c = em.trait_component(d, 'y');
    let max_c = em.max_impl(dx_c, dy_c);
    let scaled_rho = em.mul_impl(max_c, scale);
    let rho = em.zero_nan_impl(scaled_rho);
    let zero_f = em.f32_const(0.0);
    let c16384 = em.f32_const(16384.0);
    let clamped = em.clamp_impl(rho, zero_f, c16384);
    let c65536 = em.f32_const(65536.0);
    let scaled = em.mul_impl(clamped, c65536);
    let floored = em.floor_impl(scaled);
    let f_u = em.float_to_u32_impl(floored);
    let one_u = em.u32_const(1);
    let fixed_rho = em.max_impl(one_u, f_u);
    let exponent = em.ext_inst_impl(glsl::FIND_U_MSB, u32t, &[fixed_rho.id]);
    let c31 = em.u32_const(31);
    let exp_diff = em.sub_impl(c31, exponent.clone());
    let mantissa = em.shl_impl(fixed_rho, exp_diff);
    let thresholds: [u32; 15] = [
        2242560872, 2341847524, 2445529972, 2553802834, 2666869345, 2784941738, 2908241643,
        3037000500, 3171460000, 3311872530, 3458501654, 3611622603, 3771522797, 3938502376,
        4112874774,
    ];
    let mut fraction = em.i32_const(0);
    for threshold in thresholds {
        let t = em.u32_const(threshold);
        let reached = em.cmp_impl(">=", mantissa.clone(), t);
        let zero_i = em.i32_const(0);
        let one_i = em.i32_const(1);
        let inc = em.select_impl(zero_i, one_i, reached);
        fraction = em.add_impl(fraction, inc);
    }
    let exp_i = em.cast_u32_to_i32_impl(exponent);
    let sixteen_i = em.i32_const(16);
    let exp_minus = em.sub_impl(exp_i, sixteen_i.clone());
    let integral = em.mul_impl(exp_minus, sixteen_i);
    let shift16 = em.u32_const(16);
    let mode_s16 = em.shr_impl(mode.clone(), shift16);
    let upper = em.cast_u32_to_i32_impl(mode_s16);
    let shift8 = em.u32_const(8);
    let mode_s8 = em.shr_impl(mode, shift8);
    let c255 = em.u32_const(255);
    let mode_low = em.bit_and_impl(mode_s8, c255);
    let lower_raw = em.cast_u32_to_i32_impl(mode_low);
    let lower = em.min_impl(upper.clone(), lower_raw);
    let integral_frac = em.add_impl(integral, fraction);
    let with_bias = em.add_impl(integral_frac, bias);
    let lod = em.clamp_impl(with_bias, lower, upper);
    em.ctx.module.function_mut(func).return_value(lod.id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_lod_sample(ctx: &mut SpvContext, map: u8, replacement: bool) -> Id {
    let vec2f = ty(Kind::F32, 2);
    let vec4f = ty(Kind::F32, 4);
    let i32t = ty(Kind::I32, 1);
    let u32t = ty(Kind::U32, 1);
    let (func, params) = new_helper(ctx, vec4f, &[vec2f, i32t, u32t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let uv = mk(vec2f, params[0]);
    let lod = mk(i32t, params[1]);
    let mode = mk(u32t, params[2]);
    let zero_i = em.i32_const(0);
    let lod_zero = em.cmp_impl("==", lod.clone(), zero_i);
    em.if_start_impl(lod_zero);
    let zero_lod = em.i32_const(0);
    let level0 = em.sample_at_level(map, replacement, uv.clone(), zero_lod, false);
    em.ctx.module.function_mut(func).return_value(level0.id);
    em.end_if_impl();
    let five = em.u32_const(5);
    let mode_s5 = em.shr_impl(mode.clone(), five);
    let three = em.u32_const(3);
    let mip = em.bit_and_impl(mode_s5, three);
    let zero_u = em.u32_const(0);
    let mip_zero = em.cmp_impl("==", mip.clone(), zero_u);
    let three_u = em.u32_const(3);
    let mip_three = em.cmp_impl("==", mip.clone(), three_u);
    let no_mip = em.logical_impl("||", mip_zero, mip_three);
    em.if_start_impl(no_mip);
    let zero_i2 = em.i32_const(0);
    let level1 = em.sample_at_level(map, replacement, uv.clone(), zero_i2, true);
    em.ctx.module.function_mut(func).return_value(level1.id);
    em.end_if_impl();
    em.ctx.module.add_capability(Capability::ImageQuery);
    let tex = em.texture_image(map, replacement);
    let image_ty = em.ctx.image_ty;
    let image = em.emit_result(op::LOAD, image_ty, &[tex]);
    let i32_ty = spv_type_id(&mut em.ctx.module, i32t);
    let levels_id = em.emit_result(op::IMAGE_QUERY_LEVELS, i32_ty, &[image]);
    let levels = mk(i32t, levels_id);
    let one_i = em.i32_const(1);
    let levels_minus = em.sub_impl(levels, one_i);
    let sixteen_i = em.i32_const(16);
    let last = em.mul_impl(levels_minus, sixteen_i);
    let available_lod = em.min_impl(lod.clone(), last);
    let one_u2 = em.u32_const(1);
    let mip_one = em.cmp_impl("==", mip.clone(), one_u2);
    em.if_start_impl(mip_one);
    let eight_i = em.i32_const(8);
    let plus8 = em.add_impl(available_lod.clone(), eight_i);
    let four_u = em.u32_const(4);
    let nearest = em.shr_impl(plus8, four_u);
    let nearest_val = em.sample_at_level(map, replacement, uv.clone(), nearest, true);
    em.ctx
        .module
        .function_mut(func)
        .return_value(nearest_val.id);
    em.end_if_impl();
    let four_u2 = em.u32_const(4);
    let base = em.shr_impl(available_lod.clone(), four_u2);
    let first = em.sample_at_level(map, replacement, uv.clone(), base.clone(), true);
    let fifteen = em.i32_const(15);
    let weight = em.bit_and_impl(available_lod, fifteen);
    let zero_i3 = em.i32_const(0);
    let has_weight = em.cmp_impl("!=", weight.clone(), zero_i3);
    em.if_start_impl(has_weight);
    let one_i2 = em.i32_const(1);
    let next_lod = em.add_impl(base, one_i2);
    let second = em.sample_at_level(map, replacement, uv, next_lod, true);
    let sixteen_i2 = em.i32_const(16);
    let sixteen_minus = em.sub_impl(sixteen_i2, weight.clone());
    let a_weight = em.cast_to_f32_impl(sixteen_minus);
    let a = em.mul_impl(first.clone(), a_weight);
    let b_weight = em.cast_to_f32_impl(weight);
    let b = em.mul_impl(second, b_weight);
    let sum = em.add_impl(a, b);
    let sixteen_f = em.f32_const(16.0);
    let blended = em.div_impl(sum, sixteen_f);
    em.ctx.module.function_mut(func).return_value(blended.id);
    em.end_if_impl();
    em.ctx.module.function_mut(func).return_value(first.id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_lookup(ctx: &mut SpvContext) -> Id {
    let u32t = ty(Kind::U32, 1);
    let i32t = ty(Kind::I32, 1);
    let vec2i = ty(Kind::I32, 2);
    let vec2u = ty(Kind::U32, 2);
    let vec2f = ty(Kind::F32, 2);
    let vec4f = ty(Kind::F32, 4);
    let vec4i = ty(Kind::I32, 4);
    let (func, params) = new_helper(ctx, vec4i, &[u32t, vec2i, vec2f, vec2f, vec2u]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let map = mk(u32t, params[0]);
    let st = mk(vec2i, params[1]);
    let source_dx = mk(vec2f, params[2]);
    let source_dy = mk(vec2f, params[3]);
    let shifts = mk(vec2u, params[4]);
    let map_sizes = em.uniform_array_elem(4, vec4f, map.id);
    let inv = em.swizzle_impl(map_sizes, "zw");
    let st_f = em.cast_to_f32_impl(st);
    let c128 = em.f32_const(128.0);
    let st_norm = em.div_impl(st_f, c128);
    let uv = em.mul_impl(st_norm, inv);
    let four_u = em.u32_const(4);
    let map_div = em.div_impl(map.clone(), four_u);
    let one_u = em.u32_const(1);
    let word = em.add_impl(map_div, one_u);
    let c24 = em.u32_const(24);
    let four_u2 = em.u32_const(4);
    let map_rem = em.rem_impl(map.clone(), four_u2);
    let eight_u = em.u32_const(8);
    let rem_mul = em.mul_impl(map_rem, eight_u);
    let left = em.sub_impl(c24, rem_mul);
    let z_offset = em.uniform_member(9, vec4i);
    let z_word = em.dynamic_extract(z_offset, word.id);
    let z_shift = em.shl_impl(z_word, left);
    let c24b = em.u32_const(24);
    let shifted_bias = em.shr_impl(z_shift, c24b);
    let one_u2 = em.u32_const(1);
    let ones = em.vec_splat_impl(Kind::U32, 2, one_u2);
    let ones_shifted = em.shl_impl(ones, shifts);
    let divisor = em.cast_to_f32_impl(ones_shifted);
    let fog_params = em.uniform_member(6, vec4f);
    let scale = em.trait_component(fog_params, 'z');
    let map_size = em.uniform_array_elem(3, vec4f, map.id);
    let map_z = em.trait_component(map_size, 'z');
    let mode = em.float_to_u32_impl(map_z);
    let control = em.uniform_member(10, ty(Kind::U32, 4));
    let control_x = em.trait_component(control, 'x');
    let c256 = em.u32_const(256);
    let map_bit = em.shl_impl(c256, map.clone());
    let needs_mask = em.bit_and_impl(control_x, map_bit);
    let zero_u = em.u32_const(0);
    let needs_lod = em.cmp_impl("==", needs_mask, zero_u);
    let zero_i = em.i32_const(0);
    let lod_var = em.declare_var_impl("lod", i32t, Some(zero_i));
    em.if_start_impl(needs_lod);
    let lod_value = em.lod16_impl(
        source_dx.clone(),
        source_dy.clone(),
        divisor,
        scale,
        shifted_bias,
        mode.clone(),
    );
    em.store(lod_var.id, lod_value);
    em.end_if_impl();
    let lod = em.load_var_impl(&lod_var);
    let zero4 = em.f32_const(0.0);
    let zero4vec = em.vec_splat_impl(Kind::F32, 4, zero4);
    let texel_var = em.declare_var_impl("texel", vec4f, Some(zero4vec));
    let merge = em.ctx.module.new_id();
    let default_label = em.ctx.module.new_id();
    let mut labels: [Id; 8] = [0; 8];
    let mut pairs: Vec<SwitchPair> = Vec::with_capacity(8);
    for (index, slot) in labels.iter_mut().enumerate() {
        let label = em.ctx.module.new_id();
        *slot = label;
        pairs.push(SwitchPair {
            value: index as u32,
            label,
        });
    }
    em.ctx.module.function_mut(func).selection_merge(merge);
    em.ctx
        .module
        .function_mut(func)
        .switch_selector(map.id, default_label, &pairs);
    em.ctx.module.function_mut(func).start_block(default_label);
    let c255 = em.i32_const(255);
    let default_result = em.vec_splat_impl(Kind::I32, 4, c255);
    let default_id = default_result.id;
    em.ctx.module.function_mut(func).return_value(default_id);
    for (index, &label) in labels.iter().enumerate() {
        em.ctx.module.function_mut(func).start_block(label);
        let sample = em.quantized_sample_impl(index as u8, uv.clone(), lod.clone(), mode.clone());
        em.store(texel_var.id, sample);
        em.ctx.module.function_mut(func).branch(merge);
    }
    em.ctx.module.function_mut(func).start_block(merge);
    let texel = em.load_var_impl(&texel_var);
    let c255_f = em.f32_const(255.0);
    let scaled = em.mul_impl(texel, c255_f);
    let rounded = em.round_impl(scaled);
    let result = em.cast_to_i32_impl(rounded);
    let result_id = result.id;
    em.ctx.module.function_mut(func).return_value(result_id);
    em.ctx.module.finish_function(func);
    func_id
}

fn gen_shade(ctx: &mut SpvContext) -> Id {
    let bool_t = ty(Kind::Boolean, 1);
    let u32t = ty(Kind::U32, 1);
    let i32t = ty(Kind::I32, 1);
    let f32t = ty(Kind::F32, 1);
    let vec2i = ty(Kind::I32, 2);
    let vec2u = ty(Kind::U32, 2);
    let vec2f = ty(Kind::F32, 2);
    let vec3i = ty(Kind::I32, 3);
    let vec4i = ty(Kind::I32, 4);
    let vec4u = ty(Kind::U32, 4);
    let vec4f = ty(Kind::F32, 4);
    let gen_fragment_ty = ctx.gen_fragment_ty;
    let (func, params) = new_helper_with_type(ctx, gen_fragment_ty, &[f32t, bool_t]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let depth = mk(f32t, params[0]);
    let alpha_pass = mk(bool_t, params[1]);

    let vec2i_ty = spv_type_id(&mut em.ctx.module, vec2i);
    let nine = em.ctx.module.constant_u32(9);
    let coords_st_ty = em.ctx.module.type_array(vec2i_ty, nine, 8);
    let vec2f_ty = spv_type_id(&mut em.ctx.module, vec2f);
    let nine2 = em.ctx.module.constant_u32(9);
    let coords_dx_ty = em.ctx.module.type_array(vec2f_ty, nine2, 8);
    let vec2f_ty2 = spv_type_id(&mut em.ctx.module, vec2f);
    let nine3 = em.ctx.module.constant_u32(9);
    let coords_dy_ty = em.ctx.module.type_array(vec2f_ty2, nine3, 8);
    let vec3i_ty = spv_type_id(&mut em.ctx.module, vec3i);
    let five = em.ctx.module.constant_u32(5);
    let indirect_ty = em.ctx.module.type_array(vec3i_ty, five, 12);
    let vec4i_ty = spv_type_id(&mut em.ctx.module, vec4i);
    let two = em.ctx.module.constant_u32(2);
    let colours_ty = em.ctx.module.type_array(vec4i_ty, two, 16);
    let vec4i_ty2 = spv_type_id(&mut em.ctx.module, vec4i);
    let four = em.ctx.module.constant_u32(4);
    let reg_ty = em.ctx.module.type_array(vec4i_ty2, four, 16);
    let vec4i_ty3 = spv_type_id(&mut em.ctx.module, vec4i);
    let eight = em.ctx.module.constant_u32(8);
    let values_ty = em.ctx.module.type_array(vec4i_ty3, eight, 16);
    let vec4i_ty4 = spv_type_id(&mut em.ctx.module, vec4i);
    let four2 = em.ctx.module.constant_u32(4);
    let args_ty = em.ctx.module.type_array(vec4i_ty4, four2, 16);
    let bool_ty = spv_type_id(&mut em.ctx.module, bool_t);
    let four3 = em.ctx.module.constant_u32(4);
    let alpha_outcomes_ty = em.ctx.module.type_array(bool_ty, four3, 0);
    let coords_st = em.ctx.module.fn_function_variable(func, coords_st_ty);
    let coords_dx = em.ctx.module.fn_function_variable(func, coords_dx_ty);
    let coords_dy = em.ctx.module.fn_function_variable(func, coords_dy_ty);
    let indirect = em.ctx.module.fn_function_variable(func, indirect_ty);
    let colours = em.ctx.module.fn_function_variable(func, colours_ty);
    let reg = em.ctx.module.fn_function_variable(func, reg_ty);
    let values = em.ctx.module.fn_function_variable(func, values_ty);
    let args = em.ctx.module.fn_function_variable(func, args_ty);
    let alpha_outcomes = em.ctx.module.fn_function_variable(func, alpha_outcomes_ty);

    let zero_i = em.i32_const(0);
    let zero2i = em.vec_splat_impl(Kind::I32, 2, zero_i);
    let zero_f = em.f32_const(0.0);
    let zero2f = em.vec_splat_impl(Kind::F32, 2, zero_f);
    let zero_i2 = em.i32_const(0);
    let zero3i = em.vec_splat_impl(Kind::I32, 3, zero_i2);
    for index in 0..9 {
        let idx = em.u32_const(index as u32);
        em.store_array_elem(coords_st, vec2i, idx.id, zero2i.clone());
        em.store_array_elem(coords_dx, vec2f, idx.id, zero2f.clone());
        em.store_array_elem(coords_dy, vec2f, idx.id, zero2f.clone());
    }
    for index in 0..5 {
        let idx = em.u32_const(index as u32);
        em.store_array_elem(indirect, vec3i, idx.id, zero3i.clone());
    }
    let gen_coordinate = em.ctx.gen_coordinate;
    let gen_coord_ty = em.ctx.gen_coord_ty;
    for index in 0..8u8 {
        let stq = em.input_stq_impl(index);
        let idx_v = em.u32_const(u32::from(index));
        let coord_size = em.uniform_array_elem(3, vec4f, idx_v.id);
        let size = em.swizzle_impl(coord_size, "xy");
        let coord_id = em.call_typed(gen_coordinate, gen_coord_ty, &[stq, size]);
        let st = em.extract_composite(coord_id, vec2i, 0);
        let dx = em.extract_composite(coord_id, vec2f, 1);
        let dy = em.extract_composite(coord_id, vec2f, 2);
        let idx = em.u32_const(u32::from(index));
        em.store_array_elem(coords_st, vec2i, idx.id, st);
        em.store_array_elem(coords_dx, vec2f, idx.id, dx);
        em.store_array_elem(coords_dy, vec2f, idx.id, dy);
    }

    // Indirect stage lookups.
    let zero_u0 = em.u32_const(0);
    let indirect_index_var = em.declare_var_impl("indirect_index", u32t, Some(zero_u0));
    let ind_header = em.ctx.module.new_id();
    let ind_body = em.ctx.module.new_id();
    let ind_continue = em.ctx.module.new_id();
    let ind_merge = em.ctx.module.new_id();
    em.ctx.module.function_mut(func).branch(ind_header);
    em.ctx.module.function_mut(func).start_block(ind_header);
    let ind_index = em.load_var_impl(&indirect_index_var);
    let four_u = em.u32_const(4);
    let ind_loop_cond = em.cmp_impl("<", ind_index.clone(), four_u);
    em.ctx
        .module
        .function_mut(func)
        .loop_merge(ind_merge, ind_continue);
    em.ctx
        .module
        .function_mut(func)
        .branch_conditional(ind_loop_cond.id, ind_body, ind_merge);
    em.ctx.module.function_mut(func).start_block(ind_body);
    let indirect_words = em.uniform_member(11, vec4u);
    let instruction_word = em.dynamic_extract(indirect_words, ind_index.id);
    let zero_u1 = em.u32_const(0);
    let word_nonzero = em.cmp_impl("!=", instruction_word.clone(), zero_u1);
    em.if_start_impl(word_nonzero);
    let shift4 = em.u32_const(4);
    let iw_s4 = em.shr_impl(instruction_word.clone(), shift4);
    let fifteen = em.u32_const(15);
    let source_index = em.bit_and_impl(iw_s4, fifteen.clone());
    let source_st = em.load_array_elem(coords_st, vec2i, source_index.id);
    let source_dx = em.load_array_elem(coords_dx, vec2f, source_index.id);
    let source_dy = em.load_array_elem(coords_dy, vec2f, source_index.id);
    let shift8 = em.u32_const(8);
    let iw_s8 = em.shr_impl(instruction_word.clone(), shift8);
    let shift_x = em.bit_and_impl(iw_s8, fifteen.clone());
    let shift12 = em.u32_const(12);
    let iw_s12 = em.shr_impl(instruction_word.clone(), shift12);
    let shift_y = em.bit_and_impl(iw_s12, fifteen);
    let shift_vec = em.flatten_parts(vec2u, &[shift_x, shift_y]);
    let shifted_st = em.shr_impl(source_st, shift_vec.clone());
    let shift1 = em.u32_const(1);
    let iw_s1 = em.shr_impl(instruction_word.clone(), shift1);
    let seven = em.u32_const(7);
    let indirect_map = em.bit_and_impl(iw_s1, seven);
    let gen_lookup = em.ctx.gen_lookup;
    let indirect_texel = em.call_helper(
        gen_lookup,
        vec4i,
        &[indirect_map, shifted_st, source_dx, source_dy, shift_vec],
    );
    let indirect_swizzled = em.swizzle_impl(indirect_texel, "abg");
    em.store_array_elem(indirect, vec3i, ind_index.id, indirect_swizzled);
    em.end_if_impl();
    em.ctx.module.function_mut(func).branch(ind_continue);
    em.ctx.module.function_mut(func).start_block(ind_continue);
    let ind_old = em.load_var_impl(&indirect_index_var);
    let one_u = em.u32_const(1);
    let ind_next = em.add_impl(ind_old, one_u);
    em.assign_var(&indirect_index_var, ind_next);
    em.ctx.module.function_mut(func).branch(ind_header);
    em.ctx.module.function_mut(func).start_block(ind_merge);

    // Rasterized colours and the combiner registers.
    for index in 0..2u8 {
        let raster = em.input_raster_impl(index);
        let floor_raster = em.floor_impl(raster);
        let int_raster = em.cast_to_i32_impl(floor_raster);
        let idx = em.u32_const(u32::from(index));
        em.store_array_elem(colours, vec4i, idx.id, int_raster);
    }
    for index in 0..4u32 {
        let idx = em.u32_const(index);
        let colour = em.uniform_array_elem(0, vec4i, idx.id);
        em.store_array_elem(reg, vec4i, idx.id, colour);
    }
    let zero_i4 = em.i32_const(0);
    let zero4i2 = em.vec_splat_impl(Kind::I32, 4, zero_i4);
    let zero_i5 = em.i32_const(0);
    let zero2i2 = em.vec_splat_impl(Kind::I32, 2, zero_i5);
    let result_var = em.declare_var_impl("result", vec4i, Some(zero4i2.clone()));
    let coord_var = em.declare_var_impl("coord", vec2i, Some(zero2i2));
    let zero_i6 = em.i32_const(0);
    let zero4i3 = em.vec_splat_impl(Kind::I32, 4, zero_i6);
    let texel_var = em.declare_var_impl("texel", vec4i, Some(zero4i3));

    let control_u = em.uniform_member(10, vec4u);
    let control_x = em.trait_component(control_u, 'x');
    let c255_u = em.u32_const(255);
    let stage_count = em.bit_and_impl(control_x, c255_u);
    let zero_u2 = em.u32_const(0);
    let stage_index_var = em.declare_var_impl("stage_index", u32t, Some(zero_u2));
    let stage_header = em.ctx.module.new_id();
    let stage_body = em.ctx.module.new_id();
    let stage_continue = em.ctx.module.new_id();
    let stage_merge = em.ctx.module.new_id();
    em.ctx.module.function_mut(func).branch(stage_header);
    em.ctx.module.function_mut(func).start_block(stage_header);
    let stage_index = em.load_var_impl(&stage_index_var);
    let stage_cond = em.cmp_impl("<", stage_index.clone(), stage_count);
    em.ctx
        .module
        .function_mut(func)
        .loop_merge(stage_merge, stage_continue);
    em.ctx
        .module
        .function_mut(func)
        .branch_conditional(stage_cond.id, stage_body, stage_merge);
    em.ctx.module.function_mut(func).start_block(stage_body);
    let inst = em.uniform_array_elem(12, vec4u, stage_index.id);
    let inst_x = em.trait_component(inst.clone(), 'x');
    let inst_y = em.trait_component(inst.clone(), 'y');
    let inst_z = em.trait_component(inst.clone(), 'z');
    let inst_w = em.trait_component(inst.clone(), 'w');
    let fifteen_u = em.u32_const(15);
    let stage_source_index = em.bit_and_impl(inst_z.clone(), fifteen_u.clone());
    let stage_source_st = em.load_array_elem(coords_st, vec2i, stage_source_index.id);
    let stage_source_dx = em.load_array_elem(coords_dx, vec2f, stage_source_index.id);
    let stage_source_dy = em.load_array_elem(coords_dy, vec2f, stage_source_index.id);
    let shift15 = em.u32_const(15);
    let inst_z_s15 = em.shr_impl(inst_z.clone(), shift15);
    let seven_u = em.u32_const(7);
    let indirect_slot = em.bit_and_impl(inst_z_s15, seven_u);
    let indirect_sample = em.load_array_elem(indirect, vec3i, indirect_slot.id);
    let gen_stage_coord = em.ctx.gen_stage_coord;
    let coord_prev = em.load_var_impl(&coord_var);
    let stage_coord_result = em.call_helper(
        gen_stage_coord,
        vec2i,
        &[inst_z.clone(), stage_source_st, coord_prev, indirect_sample],
    );
    em.assign_var(&coord_var, stage_coord_result);
    let map = em.bit_and_impl(inst_w.clone(), fifteen_u.clone());
    let zero_i7 = em.i32_const(255);
    let texel_fill = em.vec_splat_impl(Kind::I32, 4, zero_i7);
    em.assign_var(&texel_var, texel_fill);
    let eight_u = em.u32_const(8);
    let map_lt_eight = em.cmp_impl("<", map.clone(), eight_u);
    em.if_start_impl(map_lt_eight);
    let zero_u3 = em.u32_const(0);
    let zero_shifts = em.vec_splat_impl(Kind::U32, 2, zero_u3);
    let coord_cur = em.load_var_impl(&coord_var);
    let stage_texel = em.call_helper(
        gen_lookup,
        vec4i,
        &[
            map,
            coord_cur,
            stage_source_dx,
            stage_source_dy,
            zero_shifts,
        ],
    );
    em.assign_var(&texel_var, stage_texel);
    em.end_if_impl();
    let current_texel = em.load_var_impl(&texel_var);
    let shift24 = em.u32_const(24);
    let swap = em.shr_impl(inst_x.clone(), shift24.clone());
    let gen_swizzle = em.ctx.gen_swizzle;
    let texture = em.call_helper(gen_swizzle, vec4i, &[current_texel, swap]);
    let shift4_i = em.u32_const(4);
    let inst_w_s4 = em.shr_impl(inst_w.clone(), shift4_i);
    let seven2 = em.u32_const(7);
    let channel = em.bit_and_impl(inst_w_s4, seven2);
    let zero_i8 = em.i32_const(0);
    let zero4i4 = em.vec_splat_impl(Kind::I32, 4, zero_i8);
    let raster_var = em.declare_var_impl("raster", vec4i, Some(zero4i4));
    let five_u = em.u32_const(5);
    let channel_five = em.cmp_impl("==", channel.clone(), five_u);
    let six_u = em.u32_const(6);
    let channel_six = em.cmp_impl("==", channel.clone(), six_u);
    let two_u = em.u32_const(2);
    let channel_lt_two = em.cmp_impl("<", channel.clone(), two_u);
    em.if_start_impl(channel_lt_two);
    let colour_entry = em.load_array_elem(colours, vec4i, channel.id);
    let c255_i = em.i32_const(255);
    let c255_vec = em.vec_splat_impl(Kind::I32, 4, c255_i);
    let masked_colour = em.bit_and_impl(colour_entry, c255_vec);
    let shift24b = em.u32_const(24);
    let raster_swap = em.shr_impl(inst_y.clone(), shift24b);
    let raster_value = em.call_helper(gen_swizzle, vec4i, &[masked_colour, raster_swap]);
    em.assign_var(&raster_var, raster_value);
    em.else_if_start_impl();
    let ch5_or6 = em.logical_impl("||", channel_five, channel_six.clone());
    em.else_if_cond_impl(ch5_or6);
    let shift19 = em.u32_const(19);
    let inst_w_s19 = em.shr_impl(inst_w.clone(), shift19);
    let three_u = em.u32_const(3);
    let bump_component = em.bit_and_impl(inst_w_s19, three_u);
    let zero_u4 = em.u32_const(0);
    let bump_nonzero = em.cmp_impl("!=", bump_component.clone(), zero_u4);
    em.if_start_impl(bump_nonzero);
    let shift17 = em.u32_const(17);
    let inst_w_s17 = em.shr_impl(inst_w.clone(), shift17);
    let three_u2 = em.u32_const(3);
    let bump_slot = em.bit_and_impl(inst_w_s17, three_u2);
    let bump_vector = em.load_array_elem(indirect, vec3i, bump_slot.id);
    let one_u2 = em.u32_const(1);
    let bump_index = em.sub_impl(bump_component, one_u2);
    let bump_raw = em.dynamic_extract(bump_vector, bump_index.id);
    let shift21 = em.u32_const(21);
    let inst_w_s21 = em.shr_impl(inst_w.clone(), shift21);
    let bump_mask = em.cast_u32_to_i32_impl(inst_w_s21);
    let bump = em.bit_and_impl(bump_raw, bump_mask);
    let five_b = em.u32_const(5);
    let bump_tail = em.shr_impl(bump.clone(), five_b);
    let bump_extended = em.bit_or_impl(bump.clone(), bump_tail);
    let bump_selected = em.select_impl(bump, bump_extended, channel_six);
    let bump_splat = em.vec_splat_impl(Kind::I32, 4, bump_selected);
    em.assign_var(&raster_var, bump_splat);
    em.end_if_impl();
    em.end_if_impl();

    let shift7 = em.u32_const(7);
    let inst_w_s7 = em.shr_impl(inst_w.clone(), shift7);
    let c31 = em.u32_const(31);
    let konst_colour_word = em.bit_and_impl(inst_w_s7, c31.clone());
    let gen_constant_colour = em.ctx.gen_constant_colour;
    let gen_konst = em.ctx.gen_konst;
    let konst_colour = em.call_helper(gen_constant_colour, vec3i, &[konst_colour_word]);
    let shift12 = em.u32_const(12);
    let inst_w_s12 = em.shr_impl(inst_w.clone(), shift12);
    let c31b = em.u32_const(31);
    let konst_alpha_word = em.bit_and_impl(inst_w_s12, c31b);
    let konst_alpha = em.call_helper(gen_konst, i32t, &[konst_alpha_word]);
    let k_value = em.flatten_parts(vec4i, &[konst_colour, konst_alpha]);
    let k_rgb = em.swizzle_impl(k_value.clone(), "rgb");
    for index in 0..4u32 {
        let idx = em.u32_const(index);
        let reg_value = em.load_array_elem(reg, vec4i, idx.id);
        em.store_array_elem(values, vec4i, idx.id, reg_value);
    }
    let four_idx = em.u32_const(4);
    em.store_array_elem(values, vec4i, four_idx.id, texture);
    let five_idx = em.u32_const(5);
    let raster_loaded = em.load_var_impl(&raster_var);
    em.store_array_elem(values, vec4i, five_idx.id, raster_loaded);
    let six_idx = em.u32_const(6);
    em.store_array_elem(values, vec4i, six_idx.id, k_value);
    let seven_idx = em.u32_const(7);
    let zero_i9 = em.i32_const(0);
    let zero4i5 = em.vec_splat_impl(Kind::I32, 4, zero_i9);
    em.store_array_elem(values, vec4i, seven_idx.id, zero4i5.clone());
    for arg_index in 0..4u32 {
        let colour_shift = 12 - 4 * arg_index;
        let alpha_shift = 13 - 3 * arg_index;
        let cs = em.u32_const(colour_shift);
        let sel_shifted = em.shr_impl(inst_x.clone(), cs);
        let sel_mask = em.u32_const(15);
        let sel = em.bit_and_impl(sel_shifted, sel_mask);
        let as_ = em.u32_const(alpha_shift);
        let alpha_sel_shifted = em.shr_impl(inst_y.clone(), as_);
        let alpha_sel_mask = em.u32_const(7);
        let alpha_sel = em.bit_and_impl(alpha_sel_shifted, alpha_sel_mask);
        let one_u3 = em.u32_const(1);
        let value_index = em.shr_impl(sel.clone(), one_u3);
        let value = em.load_array_elem(values, vec4i, value_index.id);
        let value_rgb = em.swizzle_impl(value.clone(), "rgb");
        let value_aaa = em.swizzle_impl(value, "aaa");
        let one_u4 = em.u32_const(1);
        let sel_odd = em.bit_and_impl(sel.clone(), one_u4);
        let zero_u5 = em.u32_const(0);
        let odd_selector = em.cmp_impl("!=", sel_odd, zero_u5);
        let mut rgb = em.select_impl(value_rgb, value_aaa, odd_selector);
        let c255_3 = em.i32_const(255);
        let white = em.vec_splat_impl(Kind::I32, 3, c255_3);
        let c12 = em.u32_const(12);
        let sel12 = em.cmp_impl("==", sel.clone(), c12);
        rgb = em.select_impl(rgb, white, sel12);
        let c128_3 = em.i32_const(128);
        let grey = em.vec_splat_impl(Kind::I32, 3, c128_3);
        let c13 = em.u32_const(13);
        let sel13 = em.cmp_impl("==", sel.clone(), c13);
        rgb = em.select_impl(rgb, grey, sel13);
        let c14 = em.u32_const(14);
        let sel14 = em.cmp_impl("==", sel.clone(), c14);
        rgb = em.select_impl(rgb, k_rgb.clone(), sel14);
        let alpha_entry = em.load_array_elem(values, vec4i, alpha_sel.id);
        let alpha_component = em.trait_component(alpha_entry, 'a');
        let arg_vector = em.flatten_parts(vec4i, &[rgb, alpha_component]);
        let mask_scalar = if arg_index == 3 {
            em.i32_const(-1)
        } else {
            em.i32_const(255)
        };
        let mask_vec = em.vec_splat_impl(Kind::I32, 4, mask_scalar);
        let masked_arg = em.bit_and_impl(arg_vector, mask_vec);
        let idx = em.u32_const(arg_index);
        em.store_array_elem(args, vec4i, idx.id, masked_arg);
    }
    let idx0 = em.u32_const(0);
    let arg0 = em.load_array_elem(args, vec4i, idx0.id);
    let idx1 = em.u32_const(1);
    let arg1 = em.load_array_elem(args, vec4i, idx1.id);
    let idx2 = em.u32_const(2);
    let arg2 = em.load_array_elem(args, vec4i, idx2.id);
    let idx3 = em.u32_const(3);
    let arg3 = em.load_array_elem(args, vec4i, idx3.id);
    let gen_combine = em.ctx.gen_combine;
    let combined_colour = em.call_helper(
        gen_combine,
        vec4i,
        &[
            arg0.clone(),
            arg1.clone(),
            arg2.clone(),
            arg3.clone(),
            inst_x.clone(),
        ],
    );
    let rgb_result = em.swizzle_impl(combined_colour, "rgb");
    let combined_alpha = em.call_helper(
        gen_combine,
        vec4i,
        &[arg0, arg1, arg2, arg3, inst_y.clone()],
    );
    let alpha_result = em.trait_component(combined_alpha, 'a');
    let shift22 = em.u32_const(22);
    let colour_dest_shift = em.shr_impl(inst_x.clone(), shift22);
    let dest_mask = em.u32_const(3);
    let colour_dest = em.bit_and_impl(colour_dest_shift, dest_mask.clone());
    let shift22b = em.u32_const(22);
    let alpha_dest_shift = em.shr_impl(inst_y.clone(), shift22b);
    let alpha_dest = em.bit_and_impl(alpha_dest_shift, dest_mask);
    let old_colour = em.load_array_elem(reg, vec4i, colour_dest.id);
    let old_colour_alpha = em.trait_component(old_colour, 'a');
    let new_colour = em.flatten_parts(vec4i, &[rgb_result.clone(), old_colour_alpha]);
    em.store_array_elem(reg, vec4i, colour_dest.id, new_colour);
    let old_alpha = em.load_array_elem(reg, vec4i, alpha_dest.id);
    let old_alpha_rgb = em.swizzle_impl(old_alpha, "rgb");
    let new_alpha = em.flatten_parts(vec4i, &[old_alpha_rgb, alpha_result.clone()]);
    em.store_array_elem(reg, vec4i, alpha_dest.id, new_alpha);
    let result_vector = em.flatten_parts(vec4i, &[rgb_result, alpha_result]);
    let c255_4 = em.i32_const(255);
    let c255_vec2 = em.vec_splat_impl(Kind::I32, 4, c255_4);
    let masked_result = em.bit_and_impl(result_vector, c255_vec2);
    em.assign_var(&result_var, masked_result);
    em.ctx.module.function_mut(func).branch(stage_continue);
    em.ctx.module.function_mut(func).start_block(stage_continue);
    let stage_old = em.load_var_impl(&stage_index_var);
    let one_u5 = em.u32_const(1);
    let stage_next = em.add_impl(stage_old, one_u5);
    em.assign_var(&stage_index_var, stage_next);
    em.ctx.module.function_mut(func).branch(stage_header);
    em.ctx.module.function_mut(func).start_block(stage_merge);

    let control_u2 = em.uniform_member(10, vec4u);
    let alpha_test = em.trait_component(control_u2, 'y');
    let result_value = em.load_var_impl(&result_var);
    let result_alpha = em.trait_component(result_value, 'a');
    let alpha_refs = em.uniform_member(5, vec4i);
    let ref_x = em.trait_component(alpha_refs.clone(), 'x');
    let ref_y = em.trait_component(alpha_refs, 'y');
    let seven_a = em.u32_const(7);
    let op_a = em.bit_and_impl(alpha_test.clone(), seven_a);
    let gen_alpha_compare = em.ctx.gen_alpha_compare;
    let compare_a = em.call_helper(
        gen_alpha_compare,
        bool_t,
        &[result_alpha.clone(), ref_x, op_a],
    );
    let shift3 = em.u32_const(3);
    let alpha_s3 = em.shr_impl(alpha_test.clone(), shift3);
    let seven_b = em.u32_const(7);
    let op_b = em.bit_and_impl(alpha_s3, seven_b);
    let compare_b = em.call_helper(gen_alpha_compare, bool_t, &[result_alpha, ref_y, op_b]);
    let shift6 = em.u32_const(6);
    let alpha_s6 = em.shr_impl(alpha_test, shift6);
    let three_l = em.u32_const(3);
    let logic = em.bit_and_impl(alpha_s6, three_l);
    let both = em.logical_impl("&&", compare_a.clone(), compare_b.clone());
    let either = em.logical_impl("||", compare_a.clone(), compare_b.clone());
    let different = em.logical_impl("!=", compare_a.clone(), compare_b.clone());
    let same = em.logical_impl("==", compare_a, compare_b);
    let outcomes = em.emit_result(
        op::COMPOSITE_CONSTRUCT,
        alpha_outcomes_ty,
        &[both.id, either.id, different.id, same.id],
    );
    em.emit_raw(op::STORE, &[alpha_outcomes, outcomes]);
    let outcomes_arr = em.load_array_elem(alpha_outcomes, bool_t, logic.id);
    let outcome_keep = em.logical_not_impl(outcomes_arr);
    em.if_start_impl(outcome_keep);
    em.discard_impl();
    em.end_if_impl();

    let control_u3 = em.uniform_member(10, vec4u);
    let mode = em.trait_component(control_u3, 'z');
    let zero_f2 = em.f32_const(0.0);
    let one_f = em.f32_const(1.0);
    let clamped_depth = em.clamp_impl(depth, zero_f2, one_f);
    let c16777215 = em.f32_const(16777215.0);
    let scaled_depth = em.mul_impl(clamped_depth, c16777215);
    let half = em.f32_const(0.5);
    let z_scaled = em.add_impl(scaled_depth, half);
    let z_max = em.i32_hex(0xffffff);
    let z_conv = em.cast_to_i32_impl(z_scaled);
    let z_int = em.min_impl(z_max, z_conv);
    let z_var = em.declare_var_impl("z", i32t, Some(z_int));
    let shift6_b = em.u32_const(6);
    let mode_high = em.shr_impl(mode.clone(), shift6_b);
    let zero_u6 = em.u32_const(0);
    let mode_high_nonzero = em.cmp_impl("!=", mode_high.clone(), zero_u6);
    em.if_start_impl(mode_high_nonzero);
    let z_texel = em.load_var_impl(&texel_var);
    let texel_alpha = em.trait_component(z_texel.clone(), 'a');
    let texel_red = em.trait_component(z_texel.clone(), 'r');
    let texel_green = em.trait_component(z_texel.clone(), 'g');
    let texel_blue = em.trait_component(z_texel, 'b');
    let eight_z = em.u32_const(8);
    let alpha_shifted = em.shl_impl(texel_alpha.clone(), eight_z);
    let z_part_one = em.bit_or_impl(alpha_shifted, texel_red.clone());
    let sixteen_z = em.u32_const(16);
    let red_s16 = em.shl_impl(texel_red, sixteen_z);
    let eight_z2 = em.u32_const(8);
    let green_s8 = em.shl_impl(texel_green, eight_z2);
    let z_part_two = em.bit_or_list_impl(&[red_s16, green_s8, texel_blue]);
    let z_sources = em.flatten_parts(vec3i, &[texel_alpha, z_part_one, z_part_two]);
    let shift4_z = em.u32_const(4);
    let mode_s4 = em.shr_impl(mode.clone(), shift4_z);
    let three_z = em.u32_const(3);
    let z_source_index = em.bit_and_impl(mode_s4, three_z);
    let z_source = em.dynamic_extract(z_sources, z_source_index.id);
    let z_offset = em.uniform_member(9, vec4i);
    let z_offset_x = em.trait_component(z_offset, 'x');
    let zero_i_z = em.i32_const(0);
    let z_var_loaded = em.load_var_impl(&z_var);
    let one_u_z = em.u32_const(1);
    let mode_high_one = em.cmp_impl("==", mode_high, one_u_z);
    let z_added = em.select_impl(zero_i_z, z_var_loaded, mode_high_one);
    let z_sum1 = em.add_impl(z_source, z_offset_x);
    let z_sum = em.add_impl(z_sum1, z_added);
    let z_mask = em.i32_hex(0xffffff);
    let z_masked = em.bit_and_impl(z_sum, z_mask);
    em.assign_var(&z_var, z_masked);
    em.end_if_impl();

    let gen_fogged = em.ctx.gen_fogged;
    let result_for_fog = em.load_var_impl(&result_var);
    let z_for_fog = em.load_var_impl(&z_var);
    let fogged = em.call_helper(
        gen_fogged,
        vec4i,
        &[result_for_fog, z_for_fog, mode.clone()],
    );
    let pixel_var = em.declare_var_impl("pixel", vec4i, Some(fogged));
    let control_u4 = em.uniform_member(10, vec4u);
    let control_w = em.trait_component(control_u4, 'w');
    let c18 = em.u32_const(18);
    let flags = em.select_impl(control_w, c18, alpha_pass);
    let flag256 = em.u32_const(256);
    let flags_256 = em.bit_and_impl(flags.clone(), flag256);
    let zero_u7 = em.u32_const(0);
    let has256 = em.cmp_impl("!=", flags_256, zero_u7);
    em.if_start_impl(has256);
    let shift9 = em.u32_const(9);
    let flags_s9 = em.shr_impl(flags.clone(), shift9);
    let logic_colour = em.cast_u32_to_i32_impl(flags_s9);
    let logic_vec = em.vec_splat_impl(Kind::I32, 4, logic_colour);
    em.assign_var(&pixel_var, logic_vec);
    em.else_if_start_impl();
    let flag128 = em.u32_const(128);
    let flags_128 = em.bit_and_impl(flags.clone(), flag128);
    let zero_u8 = em.u32_const(0);
    let has128 = em.cmp_impl("!=", flags_128, zero_u8);
    em.else_if_cond_impl(has128);
    let c255_p = em.i32_const(255);
    let white4 = em.vec_splat_impl(Kind::I32, 4, c255_p);
    let pixel_load = em.load_var_impl(&pixel_var);
    let inverted = em.sub_impl(white4, pixel_load);
    em.assign_var(&pixel_var, inverted);
    em.end_if_impl();
    let flag16 = em.u32_const(16);
    let flags_16 = em.bit_and_impl(flags.clone(), flag16);
    let zero_u9 = em.u32_const(0);
    let has16 = em.cmp_impl("!=", flags_16, zero_u9);
    em.if_start_impl(has16);
    let alpha_refs2 = em.uniform_member(5, vec4i);
    let ref_z = em.trait_component(alpha_refs2, 'z');
    em.set_component(&pixel_var, 'a', ref_z);
    em.end_if_impl();
    let format_mask = em.u32_const(15);
    let format = em.bit_and_impl(flags.clone(), format_mask);
    let two_fmt = em.u32_const(2);
    let fmt2 = em.cmp_impl("==", format.clone(), two_fmt);
    em.if_start_impl(fmt2);
    let pixel_loaded = em.load_var_impl(&pixel_var);
    let c252 = em.i32_const(252);
    let mask252 = em.vec_splat_impl(Kind::I32, 4, c252);
    let masked = em.bit_and_impl(pixel_loaded.clone(), mask252);
    let shift6_v = em.u32_const(6);
    let shift6_vec = em.vec_splat_impl(Kind::U32, 4, shift6_v);
    let shifted = em.shr_impl(pixel_loaded, shift6_vec);
    let combined = em.bit_or_impl(masked, shifted);
    em.assign_var(&pixel_var, combined);
    em.else_if_start_impl();
    let three_fmt = em.u32_const(3);
    let fmt3 = em.cmp_impl("==", format.clone(), three_fmt);
    em.else_if_cond_impl(fmt3);
    let pixel3 = em.load_var_impl(&pixel_var);
    let fmt_mask_parts = [
        em.i32_const(248),
        em.i32_const(252),
        em.i32_const(248),
        em.i32_const(0),
    ];
    let fmt_mask = em.flatten_parts(vec4i, &fmt_mask_parts);
    let shift0 = em.u32_const(5);
    let shift1 = em.u32_const(6);
    let shift2 = em.u32_const(5);
    let shift3 = em.u32_const(0);
    let fmt_shifts = em.flatten_parts(ty(Kind::U32, 4), &[shift0, shift1, shift2, shift3]);
    let masked3 = em.bit_and_impl(pixel3.clone(), fmt_mask);
    let shifted3 = em.shr_impl(pixel3, fmt_shifts);
    let combined3 = em.bit_or_impl(masked3, shifted3);
    em.assign_var(&pixel_var, combined3);
    let c255_fmt = em.i32_const(255);
    em.set_component(&pixel_var, 'a', c255_fmt);
    em.else_if_start_impl();
    let zero_fmt = em.u32_const(0);
    let fmt_ne0 = em.cmp_impl("!=", format, zero_fmt);
    em.else_if_cond_impl(fmt_ne0);
    let c255_fmt2 = em.i32_const(255);
    em.set_component(&pixel_var, 'a', c255_fmt2);
    em.end_if_impl();
    let flag64 = em.u32_const(64);
    let flags_64 = em.bit_and_impl(flags.clone(), flag64);
    let zero_u10 = em.u32_const(0);
    let has64 = em.cmp_impl("!=", flags_64, zero_u10);
    em.if_start_impl(has64);
    let depth_pixel = em.load_var_impl(&pixel_var);
    let dr = em.trait_component(depth_pixel.clone(), 'r');
    let dg = em.trait_component(depth_pixel.clone(), 'g');
    let db = em.trait_component(depth_pixel, 'b');
    let s16 = em.u32_const(16);
    let dr_s16 = em.shl_impl(dr, s16);
    let s8 = em.u32_const(8);
    let dg_s8 = em.shl_impl(dg, s8);
    let depth_z = em.bit_or_list_impl(&[dr_s16, dg_s8, db]);
    em.assign_var(&z_var, depth_z);
    em.else_if_start_impl();
    let flag32 = em.u32_const(32);
    let flags_32 = em.bit_and_impl(flags, flag32);
    let zero_u11 = em.u32_const(0);
    let has32 = em.cmp_impl("!=", flags_32, zero_u11);
    em.else_if_cond_impl(has32);
    let z_loaded = em.load_var_impl(&z_var);
    let z_mask2 = em.i32_hex(0xffff00);
    let z_masked2 = em.bit_and_impl(z_loaded, z_mask2);
    em.assign_var(&z_var, z_masked2);
    em.end_if_impl();
    let pixel_final = em.load_var_impl(&pixel_var);
    let pixel_f = em.cast_to_f32_impl(pixel_final);
    let c255_f = em.f32_const(255.0);
    let final_colour = em.div_impl(pixel_f, c255_f);
    let z_final = em.load_var_impl(&z_var);
    let final_depth = em.normalize_depth(z_final);
    let output_struct = em.emit_result(
        op::COMPOSITE_CONSTRUCT,
        gen_fragment_ty,
        &[final_colour.id, final_depth.id],
    );
    em.emit_raw(op::RETURN_VALUE, &[output_struct]);
    em.ctx.module.function_mut(func).terminated = true;
    em.ctx.module.finish_function(func);
    func_id
}

// ---------------------------------------------------------------------------
// SPIR-V module assembly.
// ---------------------------------------------------------------------------

fn setup_spv_common(ctx: &mut SpvContext, general: bool) {
    ctx.general = general;
    ctx.module.add_capability(Capability::Shader);
    let f32_id = ctx.module.type_float();
    let i32_id = ctx.module.type_int(true);
    let u32_id = ctx.module.type_int(false);
    let vec4i = ctx.module.type_vector(i32_id, 4);
    let vec4u = ctx.module.type_vector(u32_id, 4);
    let vec4f = ctx.module.type_vector(f32_id, 4);
    let len4 = ctx.module.constant_u32(4);
    let arr_vec4i_4 = ctx.module.type_array(vec4i, len4, 16);
    let len6 = ctx.module.constant_u32(6);
    let arr_vec4i_6 = ctx.module.type_array(vec4i, len6, 16);
    let len8 = ctx.module.constant_u32(8);
    let arr_vec4f_8 = ctx.module.type_array(vec4f, len8, 16);
    let mut members: Vec<Id> = Vec::with_capacity(13);
    members.push(arr_vec4i_4);
    members.push(arr_vec4i_4);
    members.push(arr_vec4i_6);
    members.push(arr_vec4f_8);
    members.push(arr_vec4f_8);
    members.push(vec4i);
    members.push(vec4f);
    members.push(vec4i);
    members.push(vec4i);
    members.push(vec4i);
    if general {
        let len16 = ctx.module.constant_u32(16);
        let arr_vec4u_16 = ctx.module.type_array(vec4u, len16, 16);
        members.push(vec4u);
        members.push(vec4u);
        members.push(arr_vec4u_16);
    }
    let uniform_struct = ctx.module.type_struct(&members);
    ctx.uniform_struct = uniform_struct;
    ctx.module.decorate(uniform_struct, Decoration::Block, &[]);
    let offsets: [u32; 13] = [0, 64, 128, 224, 352, 480, 496, 512, 528, 544, 560, 576, 592];
    for (member_index, &offset) in offsets.iter().take(members.len()).enumerate() {
        ctx.module.member_decorate(
            uniform_struct,
            member_index as u32,
            Decoration::Offset,
            &[offset],
        );
    }
    let uniform_var = ctx
        .module
        .global_variable(StorageClass::Uniform, uniform_struct);
    ctx.module
        .decorate(uniform_var, Decoration::DescriptorSet, &[0]);
    ctx.module.decorate(uniform_var, Decoration::Binding, &[0]);
    ctx.uniform_var = uniform_var;
    let f = ctx.module.type_float();
    ctx.image_ty = ctx.module.type_image(f);
    ctx.sampler_ty = ctx.module.type_sampler();
    let image_ty = ctx.image_ty;
    ctx.sampled_image_ty = ctx.module.type_sampled_image(image_ty);
    if general {
        let i = ctx.module.type_int(true);
        let fl = ctx.module.type_float();
        let vec2i = ctx.module.type_vector(i, 2);
        let vec2f = ctx.module.type_vector(fl, 2);
        let vec4f2 = ctx.module.type_vector(fl, 4);
        ctx.gen_coord_ty = ctx.module.type_struct(&[vec2i, vec2f, vec2f]);
        ctx.gen_fragment_ty = ctx.module.type_struct(&[vec4f2, fl]);
    }
}

fn add_map_bindings(ctx: &mut SpvContext, maps: u8, replacement_maps: u8) {
    for index in 0..8u8 {
        if maps & (1 << index) != 0 {
            let image_ty = ctx.image_ty;
            let image = ctx
                .module
                .global_variable(StorageClass::UniformConstant, image_ty);
            ctx.module.decorate(image, Decoration::DescriptorSet, &[0]);
            ctx.module
                .decorate(image, Decoration::Binding, &[u32::from(index + 1)]);
            ctx.map_image[usize::from(index)] = image;
            let sampler_ty = ctx.sampler_ty;
            let sampler = ctx
                .module
                .global_variable(StorageClass::UniformConstant, sampler_ty);
            ctx.module
                .decorate(sampler, Decoration::DescriptorSet, &[0]);
            ctx.module
                .decorate(sampler, Decoration::Binding, &[u32::from(index + 9)]);
            ctx.map_sampler[usize::from(index)] = sampler;
            let min_sampler = ctx
                .module
                .global_variable(StorageClass::UniformConstant, sampler_ty);
            ctx.module
                .decorate(min_sampler, Decoration::DescriptorSet, &[0]);
            ctx.module
                .decorate(min_sampler, Decoration::Binding, &[u32::from(index + 25)]);
            ctx.min_sampler[usize::from(index)] = min_sampler;
        }
        if replacement_maps & (1 << index) != 0 {
            let image_ty = ctx.image_ty;
            let replacement = ctx
                .module
                .global_variable(StorageClass::UniformConstant, image_ty);
            ctx.module
                .decorate(replacement, Decoration::DescriptorSet, &[0]);
            ctx.module
                .decorate(replacement, Decoration::Binding, &[u32::from(index + 17)]);
            ctx.replacement_image[usize::from(index)] = replacement;
        }
    }
}

fn make_input_variable(
    ctx: &mut SpvContext,
    t: Ty,
    location: Option<u32>,
    builtin: Option<BuiltIn>,
    no_perspective: bool,
    sample: bool,
) -> Id {
    let ty_id = spv_type_id(&mut ctx.module, t);
    let id = ctx.module.global_variable(StorageClass::Input, ty_id);
    if let Some(loc) = location {
        ctx.module.decorate(id, Decoration::Location, &[loc]);
    }
    if let Some(builtin) = builtin {
        ctx.module
            .decorate(id, Decoration::Builtin, &[builtin as u32]);
    }
    if no_perspective {
        ctx.module.decorate(id, Decoration::NoPerspective, &[]);
    }
    if sample {
        ctx.module.decorate(id, Decoration::Sample, &[]);
    }
    id
}

fn make_output_variable(
    ctx: &mut SpvContext,
    t: Ty,
    location: Option<u32>,
    builtin: Option<BuiltIn>,
    no_perspective: bool,
    sample: bool,
) -> Id {
    let ty_id = spv_type_id(&mut ctx.module, t);
    let id = ctx.module.global_variable(StorageClass::Output, ty_id);
    if let Some(loc) = location {
        ctx.module.decorate(id, Decoration::Location, &[loc]);
    }
    if let Some(builtin) = builtin {
        ctx.module
            .decorate(id, Decoration::Builtin, &[builtin as u32]);
    }
    if no_perspective {
        ctx.module.decorate(id, Decoration::NoPerspective, &[]);
    }
    if sample {
        ctx.module.decorate(id, Decoration::Sample, &[]);
    }
    id
}

#[derive(Default)]
struct InterfaceLists {
    vs: Vec<Id>,
    fs_colour: Vec<Id>,
    fs_depth: Vec<Id>,
}

fn setup_interfaces(
    ctx: &mut SpvContext,
    inputs: VertexInputs,
    multisampled: bool,
    include_depth_output: bool,
    lists: &mut InterfaceLists,
) {
    let vec3f = ty(Kind::F32, 3);
    let vec4f = ty(Kind::F32, 4);
    let f32t = ty(Kind::F32, 1);

    let pos_in = make_input_variable(ctx, vec4f, Some(0), None, false, false);
    ctx.vertex_in_position = pos_in;
    lists.vs.push(pos_in);
    for index in 0..2usize {
        if !inputs.raster(index) {
            continue;
        }
        let id = make_input_variable(ctx, vec4f, Some(1 + index as u32), None, false, false);
        ctx.vertex_in_raster[index] = id;
        lists.vs.push(id);
    }
    for index in 0..8usize {
        if !inputs.coord(index) {
            continue;
        }
        let id = make_input_variable(ctx, vec3f, Some(3 + index as u32), None, false, false);
        ctx.vertex_in_stq[index] = id;
        lists.vs.push(id);
    }

    let pos_out = make_output_variable(ctx, vec4f, None, Some(BuiltIn::Position), false, false);
    ctx.vertex_out_position = pos_out;
    lists.vs.push(pos_out);
    for index in 0..2usize {
        if !inputs.raster(index) {
            continue;
        }
        let id = make_output_variable(ctx, vec4f, Some(index as u32), None, true, false);
        ctx.vertex_out_raster[index] = id;
        lists.vs.push(id);
    }
    for index in 0..8usize {
        if !inputs.coord(index) {
            continue;
        }
        let id = make_output_variable(ctx, vec3f, Some(2 + index as u32), None, false, false);
        ctx.vertex_out_stq[index] = id;
        lists.vs.push(id);
    }
    if multisampled {
        ctx.module.add_capability(Capability::SampleRateShading);
        let id = make_output_variable(ctx, f32t, Some(10), None, true, true);
        ctx.vertex_out_sample_depth = id;
        lists.vs.push(id);
    }

    let frag_pos = make_input_variable(ctx, vec4f, None, Some(BuiltIn::FragCoord), false, false);
    ctx.frag_in_position = frag_pos;
    lists.fs_colour.push(frag_pos);
    lists.fs_depth.push(frag_pos);
    for index in 0..2usize {
        if !inputs.raster(index) {
            continue;
        }
        let id = make_input_variable(ctx, vec4f, Some(index as u32), None, true, false);
        ctx.frag_in_raster[index] = id;
        lists.fs_colour.push(id);
        lists.fs_depth.push(id);
    }
    for index in 0..8usize {
        if !inputs.coord(index) {
            continue;
        }
        let id = make_input_variable(ctx, vec3f, Some(2 + index as u32), None, false, false);
        ctx.frag_in_stq[index] = id;
        lists.fs_colour.push(id);
        lists.fs_depth.push(id);
    }
    if multisampled {
        let id = make_input_variable(ctx, f32t, Some(10), None, true, true);
        ctx.frag_in_sample_depth = id;
        lists.fs_colour.push(id);
        lists.fs_depth.push(id);
    }

    let colour_out = make_output_variable(ctx, vec4f, Some(0), None, false, false);
    ctx.frag_out_colour = colour_out;
    lists.fs_colour.push(colour_out);
    lists.fs_depth.push(colour_out);
    if include_depth_output {
        let depth_out =
            make_output_variable(ctx, f32t, None, Some(BuiltIn::FragDepth), false, false);
        ctx.frag_out_depth = depth_out;
        lists.fs_depth.push(depth_out);
    }
}

fn build_vertex_function(ctx: &mut SpvContext, inputs: VertexInputs, multisampled: bool) -> Id {
    let vec3f = ty(Kind::F32, 3);
    let vec4f = ty(Kind::F32, 4);
    let void_ty = ctx.module.type_void();
    let func = ctx.module.create_function(void_ty, &[]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let pos_ptr = em.ctx.vertex_in_position;
    let position = em.load(vec4f, pos_ptr);
    let out_pos = em.ctx.vertex_out_position;
    em.store(out_pos, position.clone());
    for index in 0..2usize {
        if !inputs.raster(index) {
            continue;
        }
        let in_ptr = em.ctx.vertex_in_raster[index];
        let value = em.load(vec4f, in_ptr);
        let out_ptr = em.ctx.vertex_out_raster[index];
        em.store(out_ptr, value);
    }
    for index in 0..8usize {
        if !inputs.coord(index) {
            continue;
        }
        let in_ptr = em.ctx.vertex_in_stq[index];
        let value = em.load(vec3f, in_ptr);
        let out_ptr = em.ctx.vertex_out_stq[index];
        em.store(out_ptr, value);
    }
    if multisampled {
        let z = em.trait_component(position.clone(), 'z');
        let w = em.trait_component(position, 'w');
        let depth_ratio = em.div_impl(z, w);
        let out_ptr = em.ctx.vertex_out_sample_depth;
        em.store(out_ptr, depth_ratio);
    }
    em.ctx.module.function_mut(func).return_void();
    em.ctx.module.function_mut(func).terminated = true;
    em.ctx.module.finish_function(func);
    func_id
}

fn build_specialized_fragment_function(
    ctx: &mut SpvContext,
    key: &Key,
    options: ModuleOptions,
) -> Id {
    let void_ty = ctx.module.type_void();
    let func = ctx.module.create_function(void_ty, &[]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    emit_fragment_body(&mut em, key, options);
    if !em.ctx.module.function(func).terminated {
        em.ctx.module.function_mut(func).return_void();
        em.ctx.module.function_mut(func).terminated = true;
    }
    em.ctx.module.finish_function(func);
    func_id
}

fn add_fragment_entry_point(
    ctx: &mut SpvContext,
    name: &str,
    function: Id,
    iface: &[Id],
    writes_depth: bool,
) {
    ctx.module
        .add_entry_point(ExecutionModel::Fragment, function, name, iface);
    ctx.module
        .add_execution_mode(function, ExecutionMode::OriginUpperLeft);
    if writes_depth {
        ctx.module
            .add_execution_mode(function, ExecutionMode::DepthReplacing);
    }
}

fn build_general_colour_entry(
    ctx: &mut SpvContext,
    name: &str,
    alpha_pass: bool,
    use_sample_depth: bool,
    iface: &[Id],
) {
    let vec4f = ty(Kind::F32, 4);
    let void_ty = ctx.module.type_void();
    let gen_shade = ctx.gen_shade;
    let gen_fragment_ty = ctx.gen_fragment_ty;
    let func = ctx.module.create_function(void_ty, &[]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let depth_input = if use_sample_depth {
        em.input_sample_depth_impl()
    } else {
        em.input_position_z_impl()
    };
    let pass = em.bool_const(alpha_pass);
    let result_id = em.call_typed(gen_shade, gen_fragment_ty, &[depth_input, pass]);
    let colour = em.extract_composite(result_id, vec4f, 0);
    let out = em.ctx.frag_out_colour;
    em.store(out, colour);
    em.ctx.module.function_mut(func).return_void();
    em.ctx.module.function_mut(func).terminated = true;
    em.ctx.module.finish_function(func);
    ctx.module
        .add_entry_point(ExecutionModel::Fragment, func_id, name, iface);
    ctx.module
        .add_execution_mode(func_id, ExecutionMode::OriginUpperLeft);
}

fn build_general_depth_entry(
    ctx: &mut SpvContext,
    name: &str,
    alpha_pass: bool,
    use_sample_depth: bool,
    iface: &[Id],
) {
    let vec4f = ty(Kind::F32, 4);
    let f32t = ty(Kind::F32, 1);
    let void_ty = ctx.module.type_void();
    let gen_shade = ctx.gen_shade;
    let gen_fragment_ty = ctx.gen_fragment_ty;
    let func = ctx.module.create_function(void_ty, &[]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let depth_input = if use_sample_depth {
        em.input_sample_depth_impl()
    } else {
        em.input_position_z_impl()
    };
    let pass = em.bool_const(alpha_pass);
    let result_id = em.call_typed(gen_shade, gen_fragment_ty, &[depth_input, pass]);
    let colour = em.extract_composite(result_id, vec4f, 0);
    let depth = em.extract_composite(result_id, f32t, 1);
    let colour_out = em.ctx.frag_out_colour;
    em.store(colour_out, colour);
    let depth_out = em.ctx.frag_out_depth;
    em.store(depth_out, depth);
    em.ctx.module.function_mut(func).return_void();
    em.ctx.module.function_mut(func).terminated = true;
    em.ctx.module.finish_function(func);
    ctx.module
        .add_entry_point(ExecutionModel::Fragment, func_id, name, iface);
    ctx.module
        .add_execution_mode(func_id, ExecutionMode::OriginUpperLeft);
    ctx.module
        .add_execution_mode(func_id, ExecutionMode::DepthReplacing);
}

fn build_general_early_entry(ctx: &mut SpvContext, name: &str, iface: &[Id]) {
    let void_ty = ctx.module.type_void();
    let func = ctx.module.create_function(void_ty, &[]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let zero = em.f32_const(0.0);
    let black = em.vec_splat_impl(Kind::F32, 4, zero);
    let out = em.ctx.frag_out_colour;
    em.store(out, black);
    em.ctx.module.function_mut(func).return_void();
    em.ctx.module.function_mut(func).terminated = true;
    em.ctx.module.finish_function(func);
    ctx.module
        .add_entry_point(ExecutionModel::Fragment, func_id, name, iface);
    ctx.module
        .add_execution_mode(func_id, ExecutionMode::OriginUpperLeft);
}

fn build_general_early_depth_entry(
    ctx: &mut SpvContext,
    name: &str,
    use_sample_depth: bool,
    iface: &[Id],
) {
    let void_ty = ctx.module.type_void();
    let func = ctx.module.create_function(void_ty, &[]);
    let func_id = ctx.module.function(func).id;
    let mut em = SpirvEmitter {
        ctx: &mut *ctx,
        func,
    };
    let depth_input = if use_sample_depth {
        em.input_sample_depth_impl()
    } else {
        em.input_position_z_impl()
    };
    let zero = em.f32_const(0.0);
    let one = em.f32_const(1.0);
    let clamped = em.clamp_impl(depth_input, zero, one);
    let c16777215 = em.f32_const(16777215.0);
    let scaled = em.mul_impl(clamped, c16777215);
    let half = em.f32_const(0.5);
    let z_scaled = em.add_impl(scaled, half);
    let z_max = em.i32_hex(0xffffff);
    let converted = em.cast_to_i32_impl(z_scaled);
    let limited = em.min_impl(z_max, converted);
    let mask = em.i32_hex(0xffff00);
    let masked = em.bit_and_impl(limited, mask);
    let depth = em.normalize_depth(masked);
    let zero2 = em.f32_const(0.0);
    let black = em.vec_splat_impl(Kind::F32, 4, zero2);
    let colour_out = em.ctx.frag_out_colour;
    em.store(colour_out, black);
    let depth_out = em.ctx.frag_out_depth;
    em.store(depth_out, depth);
    em.ctx.module.function_mut(func).return_void();
    em.ctx.module.function_mut(func).terminated = true;
    em.ctx.module.finish_function(func);
    ctx.module
        .add_entry_point(ExecutionModel::Fragment, func_id, name, iface);
    ctx.module
        .add_execution_mode(func_id, ExecutionMode::OriginUpperLeft);
    ctx.module
        .add_execution_mode(func_id, ExecutionMode::DepthReplacing);
}

fn build_utility_binding(module: &mut Module, binding: u32, storage: StorageClass, t: Id) -> Id {
    let id = module.global_variable(storage, t);
    module.decorate(id, Decoration::DescriptorSet, &[0]);
    module.decorate(id, Decoration::Binding, &[binding]);
    id
}

fn build_module_spirv(key: &Key, options: ModuleOptions, features: NativeFeatures) -> Vec<u32> {
    let mut ctx = SpvContext::new();
    setup_spv_common(&mut ctx, false);
    let used = used_maps_and_coords(key);
    let direct_maps: u8 = if options.replacements {
        key.direct_colour_maps()
    } else {
        0
    };
    add_map_bindings(&mut ctx, used.maps, direct_maps);
    ctx.anisotropic_maps = options.anisotropic_maps;
    ctx.anisotropy = options.anisotropy;
    let writes_depth = writes_frag_depth(key, options.efb);
    let mut lists = InterfaceLists::default();
    setup_interfaces(
        &mut ctx,
        options.inputs,
        options.multisampled,
        writes_depth,
        &mut lists,
    );
    let vertex = build_vertex_function(&mut ctx, options.inputs, options.multisampled);
    ctx.module
        .add_entry_point(ExecutionModel::Vertex, vertex, "vs_main", &lists.vs);
    if features.logic_op != 0 && matches!(options.efb.format, Some(1) | Some(2)) {
        ctx.logic_op = features.logic_op;
        if options.multisampled {
            ctx.module.add_capability(Capability::SampleRateShading);
            let f = ctx.module.type_float();
            let ms_ty = ctx.module.type_image_2d(f, true);
            ctx.ms_image_ty = ms_ty;
            let sample = make_input_variable(
                &mut ctx,
                ty(Kind::I32, 1),
                None,
                Some(BuiltIn::SampleId),
                false,
                false,
            );
            ctx.logic_sample = sample;
            ctx.module.decorate(sample, Decoration::Flat, &[]);
            lists.fs_colour.push(sample);
            lists.fs_depth.push(sample);
        }
        let binding = if options.replacements { 33 } else { 17 };
        let image_ty = if options.multisampled {
            ctx.ms_image_ty
        } else {
            ctx.image_ty
        };
        let logic_image = build_utility_binding(
            &mut ctx.module,
            binding,
            StorageClass::UniformConstant,
            image_ty,
        );
        ctx.logic_image = logic_image;
    }
    if features.dual_source {
        let secondary =
            make_output_variable(&mut ctx, ty(Kind::F32, 4), Some(0), None, false, false);
        ctx.frag_secondary = secondary;
        let colour = ctx.frag_out_colour;
        ctx.module.decorate(colour, Decoration::Index, &[0]);
        ctx.module.decorate(secondary, Decoration::Index, &[1]);
        lists.fs_colour.push(secondary);
        lists.fs_depth.push(secondary);
    }
    let fragment = build_specialized_fragment_function(&mut ctx, key, options);
    let iface: &[Id] = if writes_depth {
        &lists.fs_depth
    } else {
        &lists.fs_colour
    };
    add_fragment_entry_point(&mut ctx, "fs_main", fragment, iface, writes_depth);
    if features.early_tests {
        ctx.module
            .add_execution_mode(fragment, ExecutionMode::EarlyFragmentTests);
    }
    ctx.module.finish()
}

fn build_general_spirv(multisampled: bool) -> Vec<u32> {
    let mut ctx = SpvContext::new();
    setup_spv_common(&mut ctx, true);
    add_map_bindings(&mut ctx, 0xff, 0);
    let mut lists = InterfaceLists::default();
    setup_interfaces(&mut ctx, VertexInputs::ALL, multisampled, true, &mut lists);
    let vertex = build_vertex_function(&mut ctx, VertexInputs::ALL, multisampled);
    ctx.module
        .add_entry_point(ExecutionModel::Vertex, vertex, "vs_main", &lists.vs);

    let id = gen_coordinate(&mut ctx);
    ctx.gen_coordinate = id;
    let id = gen_wrap_axis(&mut ctx);
    ctx.gen_wrap_axis = id;
    let id = gen_swizzle(&mut ctx);
    ctx.gen_swizzle = id;
    let id = gen_konst(&mut ctx);
    ctx.gen_konst = id;
    let id = gen_constant_colour(&mut ctx);
    ctx.gen_constant_colour = id;
    let id = gen_alpha_compare(&mut ctx);
    ctx.gen_alpha_compare = id;
    let id = gen_combine(&mut ctx);
    ctx.gen_combine = id;
    let id = gen_stage_coord(&mut ctx);
    ctx.gen_stage_coord = id;
    let id = gen_fogged(&mut ctx);
    ctx.gen_fogged = id;
    let id = gen_lookup(&mut ctx);
    ctx.gen_lookup = id;
    let id = gen_shade(&mut ctx);
    ctx.gen_shade = id;

    let colour_interface = lists.fs_colour.clone();
    let depth_interface = lists.fs_depth.clone();
    build_general_colour_entry(&mut ctx, "fs_main", false, false, &colour_interface);
    build_general_colour_entry(&mut ctx, "fs_alpha", true, false, &colour_interface);
    build_general_depth_entry(&mut ctx, "fs_depth", false, multisampled, &depth_interface);
    build_general_depth_entry(
        &mut ctx,
        "fs_alpha_depth",
        true,
        multisampled,
        &depth_interface,
    );
    build_general_early_entry(&mut ctx, "fs_early", &colour_interface);
    build_general_early_depth_entry(&mut ctx, "fs_early_depth", multisampled, &depth_interface);
    ctx.module.finish()
}

fn build_utility_spirv(kind: Utility) -> Vec<u32> {
    let mut ctx = SpvContext::new();
    ctx.module.add_capability(Capability::Shader);
    let uv = kind.uses_uv();
    let index = make_input_variable(
        &mut ctx,
        ty(Kind::I32, 1),
        None,
        Some(BuiltIn::VertexIndex),
        false,
        false,
    );
    let pos = make_output_variable(
        &mut ctx,
        ty(Kind::F32, 4),
        None,
        Some(BuiltIn::Position),
        false,
        false,
    );
    ctx.vertex_out_position = pos;
    if uv {
        let stq = make_output_variable(&mut ctx, ty(Kind::F32, 2), Some(0), None, false, false);
        ctx.vertex_out_stq[0] = stq;
    }
    let void_ty = ctx.module.type_void();
    let vs = ctx.module.create_function(void_ty, &[]);
    let vs_id = ctx.module.function(vs).id;
    let mut vertex = SpirvEmitter {
        ctx: &mut ctx,
        func: vs,
    };
    let index_loaded = vertex.load(ty(Kind::I32, 1), index);
    let idx_u = vertex.cast_s32_to_u32_impl(index_loaded);
    utility_vertex(&mut vertex, idx_u, uv);
    vertex.ctx.module.function_mut(vs).return_void();
    vertex.ctx.module.function_mut(vs).terminated = true;
    vertex.ctx.module.finish_function(vs);
    let mut vs_io = vec![index, ctx.vertex_out_position];
    if uv {
        vs_io.push(ctx.vertex_out_stq[0]);
    }
    ctx.module
        .add_entry_point(ExecutionModel::Vertex, vs_id, "vs_main", &vs_io);

    let void_ty2 = ctx.module.type_void();
    let fs = ctx.module.create_function(void_ty2, &[]);
    let fs_id = ctx.module.function(fs).id;
    let mut em = SpirvEmitter {
        ctx: &mut ctx,
        func: fs,
    };
    let mut input = UtilityInputs::default();
    if kind.is_copy() {
        input.overrides = CopyOverrides::declare(&mut em);
    }
    if kind.uniform_count() > 0 {
        let count = kind.uniform_count();
        let member_ty = spv_type_id(&mut em.ctx.module, kind.uniform_type());
        let members = vec![member_ty; count as usize];
        let block = em.ctx.module.type_struct(&members);
        em.ctx.module.decorate(block, Decoration::Block, &[]);
        let binding = kind.uniform_binding();
        let uniform_var =
            build_utility_binding(&mut em.ctx.module, binding, StorageClass::Uniform, block);
        em.ctx.uniform_var = uniform_var;
        for i in 0..count {
            em.ctx
                .module
                .member_decorate(block, i, Decoration::Offset, &[i * 16]);
            input.params[i as usize] = em.uniform_member(i, kind.uniform_type());
        }
    }
    if kind != Utility::Fill && kind != Utility::ColourFill {
        let f = em.ctx.module.type_float();
        let image_ty = em.ctx.module.type_image(f);
        em.ctx.image_ty = image_ty;
        if kind == Utility::CopyMs {
            let ms_ty = em.ctx.module.type_image_2d(f, true);
            em.ctx.ms_image_ty = ms_ty;
        }
        let image0_ty = if kind == Utility::CopyMs {
            em.ctx.ms_image_ty
        } else {
            em.ctx.image_ty
        };
        let image0 = build_utility_binding(
            &mut em.ctx.module,
            0,
            StorageClass::UniformConstant,
            image0_ty,
        );
        em.ctx.map_image[0] = image0;
        if kind.is_copy() {
            let image_ty2 = em.ctx.image_ty;
            let image1 = build_utility_binding(
                &mut em.ctx.module,
                1,
                StorageClass::UniformConstant,
                image_ty2,
            );
            em.ctx.map_image[1] = image1;
        }
        if kind == Utility::Join {
            let image2 = build_utility_binding(
                &mut em.ctx.module,
                2,
                StorageClass::UniformConstant,
                image_ty,
            );
            em.ctx.map_image[2] = image2;
        }
    }
    let varying = if uv {
        make_input_variable(em.ctx, ty(Kind::F32, 2), Some(0), None, false, false)
    } else {
        make_input_variable(
            em.ctx,
            ty(Kind::F32, 4),
            None,
            Some(BuiltIn::FragCoord),
            false,
            false,
        )
    };
    if uv {
        input.uv = em.load(ty(Kind::F32, 2), varying);
        if !kind.is_display() {
            input.srgb = em.utility_constant(0, "srgb", UtilityDefault::Bool(false));
            input.has_srgb = true;
        }
        let sampler_ty = em.ctx.module.type_sampler();
        em.ctx.sampler_ty = sampler_ty;
        let image_ty = em.ctx.image_ty;
        let sampled_ty = em.ctx.module.type_sampled_image(image_ty);
        em.ctx.sampled_image_ty = sampled_ty;
        let sampler0 = build_utility_binding(
            &mut em.ctx.module,
            1,
            StorageClass::UniformConstant,
            sampler_ty,
        );
        em.ctx.map_sampler[0] = sampler0;
        if kind == Utility::Weave {
            let image_ty2 = em.ctx.image_ty;
            let image2 = build_utility_binding(
                &mut em.ctx.module,
                2,
                StorageClass::UniformConstant,
                image_ty2,
            );
            em.ctx.map_image[2] = image2;
            em.ctx.map_sampler[2] = em.ctx.map_sampler[0];
        }
    } else {
        input.position = em.load(ty(Kind::F32, 4), varying);
    }
    let colour = make_output_variable(em.ctx, ty(Kind::F32, 4), Some(0), None, false, false);
    em.ctx.frag_out_colour = colour;
    if kind == Utility::Fill {
        let depth = make_output_variable(
            em.ctx,
            ty(Kind::F32, 1),
            None,
            Some(BuiltIn::FragDepth),
            false,
            false,
        );
        em.ctx.frag_out_depth = depth;
    }
    utility_body(&mut em, kind, &input);
    em.ctx.module.finish_function(fs);
    let mut fs_io = vec![varying, ctx.frag_out_colour];
    if kind == Utility::Fill {
        fs_io.push(ctx.frag_out_depth);
    }
    ctx.module
        .add_entry_point(ExecutionModel::Fragment, fs_id, "fs_main", &fs_io);
    ctx.module
        .add_execution_mode(fs_id, ExecutionMode::OriginUpperLeft);
    if kind == Utility::Fill {
        ctx.module
            .add_execution_mode(fs_id, ExecutionMode::DepthReplacing);
    }
    ctx.module.finish()
}

fn module_spirv(
    key: &Key,
    efb: crate::EfbOutput,
    anisotropy: u8,
    anisotropic_maps: u8,
    multisampled: bool,
    replacements: bool,
    inputs: VertexInputs,
) -> Vec<u32> {
    let options = ModuleOptions {
        efb,
        anisotropy,
        anisotropic_maps,
        multisampled,
        replacements,
        inputs,
    };
    build_module_spirv(key, options, NativeFeatures::default())
}

/// Generates a SPIR-V 1.3 module for Vulkan 1.1 with `vs_main` and `fs_main` entry points,
/// semantically equivalent to [`wgsl`]. Clip-space y is not flipped in the shader; Vulkan
/// pipelines use a negative-height viewport to match WGSL's coordinate convention.
pub fn spirv(key: &Key) -> Vec<u32> {
    efb_spirv(key, crate::EfbOutput::default())
}

pub fn efb_spirv(key: &Key, efb: crate::EfbOutput) -> Vec<u32> {
    enhanced_efb_spirv(key, efb, 1, 0, false, false)
}

/// SPIR-V version of [`enhanced_efb_wgsl`].
pub fn enhanced_efb_spirv(
    key: &Key,
    efb: crate::EfbOutput,
    anisotropy: u8,
    anisotropic_maps: u8,
    multisampled: bool,
    replacements: bool,
) -> Vec<u32> {
    module_spirv(
        key,
        efb,
        anisotropy,
        anisotropic_maps,
        multisampled,
        replacements,
        VertexInputs::ALL,
    )
}

/// SPIR-V version of [`trimmed_efb_wgsl`].
pub fn trimmed_efb_spirv(
    key: &Key,
    efb: crate::EfbOutput,
    anisotropy: u8,
    anisotropic_maps: u8,
    multisampled: bool,
    replacements: bool,
) -> Vec<u32> {
    module_spirv(
        key,
        efb,
        anisotropy,
        anisotropic_maps,
        multisampled,
        replacements,
        vertex_inputs(key),
    )
}

/// SPIR-V version of [`general_wgsl`].
pub fn general_spirv(multisampled: bool) -> Vec<u32> {
    build_general_spirv(multisampled)
}

pub fn utility_spirv(kind: Utility) -> Vec<u32> {
    build_utility_spirv(kind)
}

pub(crate) fn emit_module_spirv(
    key: &Key,
    options: ModuleOptions,
    features: NativeFeatures,
) -> Vec<u32> {
    build_module_spirv(key, options, features)
}
