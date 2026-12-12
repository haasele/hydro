import numpy as np

a = np.arange(6, dtype=np.int64).reshape(2, 3)
b = np.ones((2, 3), dtype=np.int64)
print("a", a.tolist())
print("sum", (a + b).tolist())
print("matmul", (a @ b.T).tolist())
print("mean", float(a.mean()), "sum", int(a.sum()))
print("broadcast", (np.arange(3) + np.array([[10], [20]])).tolist())
print("linalg", np.linalg.solve(np.array([[2.0, 1.0], [1.0, 3.0]]), np.array([1.0, 2.0])).tolist())
print("dtype", (a.astype(np.float64) * 2).dtype.name)
print("slice", a[:, 1:].tolist())
print("where", np.where(a > 2, a, 0).tolist())
