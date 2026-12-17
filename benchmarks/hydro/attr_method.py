class P:
    def __init__(self, a, b):
        self.a = a
        self.b = b

    def total(self):
        return self.a + self.b


p = P(1, 2)
n = 300000
i = 0
total = 0
while i < n:
    total = p.total()
    i += 1
print(total)
