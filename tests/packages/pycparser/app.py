from pycparser import c_parser

parser = c_parser.CParser()
source = """
    int add(int a, int b) {
        return a + b;
    }

    struct Point {
        int x;
        int y;
    };
"""
ast = parser.parse(source)
function = ast.ext[0]
print("function", function.decl.name, function.decl.type.type.names)
print("params", [param.name for param in function.decl.type.args.params])
print("return", function.body.block_items[0].expr.op)
print("struct", ast.ext[1].name, [decl.name for decl in ast.ext[1].type.decls])
print("count", len(ast.ext))
