import pyarrow as pa
import pyarrow.compute as pc

table = pa.table({"a": [1, 2, 3], "b": ["x", "y", "z"]})
print("rows", table.num_rows, "columns", table.column_names)
print("column", table.column("a").to_pylist())
print("sum", pc.sum(table.column("a")).as_py())
filtered = table.filter(pc.greater(table.column("a"), 1))
print("filtered", filtered.to_pydict())
print("schema", table.schema.field("b").type)
print("batch", table.to_batches()[0].num_rows)
