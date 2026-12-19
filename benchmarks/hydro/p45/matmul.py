def matmul(a, bt):
    return [[sum(x * y for x, y in zip(row, col)) for col in bt] for row in a]

n = 45
a = [[float(i + j) for j in range(n)] for i in range(n)]
b = [[float(i * j % 7) for j in range(n)] for i in range(n)]
bt = [[b[r][c] for r in range(n)] for c in range(n)]
r = matmul(a, bt)
print(len(r), r[0][0], r[44][44])
