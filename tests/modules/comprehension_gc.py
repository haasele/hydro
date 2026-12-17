"""Comprehension and display keys survive collections triggered by their values."""
def run():
    for n in range(300):
        d = {str(i): [i, i] for i in range(40)}
        assert len(d) == 40
        e = {(i, str(i)): [i] for i in range(20)}
        assert len(e) == 20
        s = {str(i) + "x" for i in range(30)}
        assert len(s) == 30
    return "ok"
print(run())


def literals():
    for n in range(300):
        d = {str(n) + "a": [n], str(n) + "b": [n, n], (n, str(n)): {n: [n]}}
        assert len(d) == 3, len(d)
        t = [(str(i), [i]) for i in range(20)]
        assert len(dict(t)) == 20
    return "ok"


print(literals())
