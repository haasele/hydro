import numpy as np
from scipy import linalg, optimize, stats

matrix = np.array([[2.0, 1.0], [1.0, 3.0]])
print("inv", linalg.inv(matrix).tolist())
print("det", float(linalg.det(matrix)))
print("solve", linalg.solve(matrix, np.array([1.0, 2.0])).tolist())

result = optimize.minimize_scalar(lambda x: (x - 3.0) ** 2)
print("minimum", round(float(result.x), 6), result.success)

print("cdf", round(float(stats.norm.cdf(0.0)), 6))
print("mean", float(stats.norm.mean()))
print("binom", round(float(stats.binom.pmf(2, 4, 0.5)), 6))
