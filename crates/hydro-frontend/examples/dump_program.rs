use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing path argument")
    })?;
    match hydro_frontend::check_file(Path::new(&path)) {
        Ok(program) => {
            for (index, function) in program.functions.iter().enumerate() {
                println!(
                    "=== function {index} {} locals={}",
                    function.name,
                    function.locals.len()
                );
                for param in &function.params {
                    println!("  param {:?}", param);
                }
                for local in &function.locals {
                    println!("  local {} {:?}", local.name, local.ty);
                }
                for stmt in &function.body {
                    println!("  {stmt:?}");
                }
            }
            println!("initializers: {:?}", program.initializers);
            println!("main: {}", program.main);
        }
        Err(diags) => {
            for d in diags {
                println!("{d:?}");
            }
        }
    }
    Ok(())
}
