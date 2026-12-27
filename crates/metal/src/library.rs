//! MSL libraries and their functions (`zig/metal/pipeline.zig` `compileLibrary`, `function`).

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{msg_send, sel};
use objc2_foundation::NSString;
use objc2_metal::{
    MTLCompileOptions, MTLDataType, MTLDevice as _, MTLFunction, MTLFunctionConstantValues,
    MTLLibrary,
};

use crate::device::{Device, Error};

pub type Library = ProtocolObject<dyn MTLLibrary>;
pub type Function = ProtocolObject<dyn MTLFunction>;

/// `MTLMathModeSafe` and `MTLMathFloatingPointFunctionsPrecise`.
const MATH_MODE_SAFE: isize = 0;
const MATH_FUNCTIONS_PRECISE: isize = 1;

/// Compiles MSL source with safe math and precise floating-point functions, or with fast
/// math disabled on systems that only expose the older option.
pub fn compile(device: &Device, source: &str) -> Result<Retained<Library>, Error> {
    let source = NSString::from_str(source);
    let options = MTLCompileOptions::new();
    if options.respondsToSelector(sel!(setMathMode:)) {
        // SAFETY: both selectors exist when `setMathMode:` does (they arrived together), and
        // each takes one NSInteger enumeration value.
        unsafe {
            let _: () = msg_send![&options, setMathMode: MATH_MODE_SAFE];
            let _: () = msg_send![&options, setMathFloatingPointFunctions: MATH_FUNCTIONS_PRECISE];
        }
    } else {
        options.setFastMathEnabled(false);
    }
    device
        .device
        .newLibraryWithSource_options_error(&source, Some(&options))
        .map_err(|error| {
            Error::Validation(format!(
                "MSL compilation failed: {}",
                error.localizedDescription()
            ))
        })
}

/// Looks up `name`, specialised with `constants` (name and value) when the function declares
/// any. Booleans take 0 or 1, integers whole values in range, floats finite `f32` values.
pub fn function(
    library: &Library,
    name: &str,
    constants: &[(&str, f64)],
) -> Result<Retained<Function>, Error> {
    let invalid = |what: &str| Error::Validation(format!("Metal function {name}: {what}"));
    let ns_name = NSString::from_str(name);
    let generic = library
        .newFunctionWithName(&ns_name)
        .ok_or_else(|| invalid("no such entry point"))?;
    let dictionary = generic.functionConstantsDictionary();
    if constants.is_empty() && dictionary.count() == 0 {
        return Ok(generic);
    }
    let values = MTLFunctionConstantValues::new();
    for &(key, value) in constants {
        let ns_key = NSString::from_str(key);
        let constant = dictionary
            .get(&ns_key)
            .ok_or_else(|| invalid("unknown constant"))?;
        // SAFETY: a property read on a constant reflected from this function.
        let data_type = unsafe { constant.r#type() };
        let set = |pointer: NonNull<c_void>| {
            // SAFETY: `pointer` points at a value of exactly the type `data_type` names, and
            // Metal copies it before returning.
            unsafe { values.setConstantValue_type_withName(pointer, data_type, &ns_key) }
        };
        match data_type {
            MTLDataType::Bool => {
                if value != 0.0 && value != 1.0 {
                    return Err(invalid("boolean constant is not 0 or 1"));
                }
                let mut v = u8::from(value == 1.0);
                set(NonNull::from(&mut v).cast());
            }
            MTLDataType::UInt => {
                if !(0.0..=u32::MAX as f64).contains(&value) || value.trunc() != value {
                    return Err(invalid("unsigned constant out of range"));
                }
                let mut v = value as u32;
                set(NonNull::from(&mut v).cast());
            }
            MTLDataType::Int => {
                if !(i32::MIN as f64..=i32::MAX as f64).contains(&value) || value.trunc() != value {
                    return Err(invalid("integer constant out of range"));
                }
                let mut v = value as i32;
                set(NonNull::from(&mut v).cast());
            }
            MTLDataType::Float => {
                if !value.is_finite() || value.abs() > f32::MAX as f64 {
                    return Err(invalid("float constant out of range"));
                }
                let mut v = value as f32;
                set(NonNull::from(&mut v).cast());
            }
            _ => return Err(invalid("unsupported constant type")),
        }
    }
    library
        .newFunctionWithName_constantValues_error(&ns_name, &values)
        .map_err(|error| invalid(&error.localizedDescription().to_string()))
}
