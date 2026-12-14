//! AOT object-file backend (`tea build`).

use std::collections::BTreeSet;

use cranelift_module::default_libcall_names;
use cranelift_object::object::SectionKind;
use cranelift_object::{ObjectBuilder, ObjectModule};
use hydro_ir::{Program, SemanticsMode};

use crate::lower::{build_isa, lower_program_with_cold};
use crate::{aot_metadata, size_report, CodegenError, CodegenOptions};

/// Section carrying the semantics-mode marker in a Hydro-native AOT object.
pub(crate) const AOT_SECTION: &str = ".hydro.aot";

pub(crate) fn compile(
    program: &Program,
    options: &CodegenOptions,
    semantics: SemanticsMode,
    function_sections: bool,
) -> Result<Vec<u8>, CodegenError> {
    let cold = BTreeSet::new();
    compile_with_cold(program, options, semantics, function_sections, &cold)
}

pub(crate) fn compile_with_cold(
    program: &Program,
    options: &CodegenOptions,
    semantics: SemanticsMode,
    function_sections: bool,
    cold_functions: &BTreeSet<String>,
) -> Result<Vec<u8>, CodegenError> {
    let isa = build_isa(true)?;
    let mut builder = ObjectBuilder::new(isa, "hydro_module", default_libcall_names())
        .map_err(|e| CodegenError::new(format!("cannot create object builder: {e}")))?;
    builder.per_function_section(function_sections);
    let mut module = ObjectModule::new(builder);

    lower_program_with_cold(&mut module, program, options, cold_functions)?;

    let mut product = module.finish();
    // Default artifacts stay byte-for-byte what they were before the
    // semantics mode existed. A Hydro-native object carries a readable marker
    // so a cache or linker can reject a mismatching artifact.
    if semantics != SemanticsMode::PythonCompatible {
        let section = product.object.add_section(
            Vec::new(),
            AOT_SECTION.as_bytes().to_vec(),
            SectionKind::ReadOnlyData,
        );
        product
            .object
            .append_section_data(section, &aot_metadata(semantics), 1);
    }
    let bytes = product
        .emit()
        .map_err(|e| CodegenError::new(format!("cannot emit object file: {e}")))?;
    size_report::update_object_size_report(program, &bytes, semantics);
    Ok(bytes)
}
