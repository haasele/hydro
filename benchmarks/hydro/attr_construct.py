class P:
    def __init__(self, a, b):
        self.a = a
        self.b = b

    def total(self):
        return self.a + self.b


n = 300000
i = 0
p = None
while i < n:
    p = P(i, i)
    i += 1
print(p.a + p.b)
