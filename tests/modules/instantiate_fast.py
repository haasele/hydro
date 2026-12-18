import abc

log = []

class Plain:
    def __init__(self, a, b):
        self.a = a
        self.b = b

class Child(Plain):
    def __init__(self, a):
        super().__init__(a, a * 2)
        self.c = 3

class WithNew:
    def __new__(cls, x):
        log.append("new")
        return super().__new__(cls)
    def __init__(self, x):
        log.append("init")
        self.x = x

class Meta(type):
    def __call__(cls, *a):
        log.append("meta")
        return type.__call__(cls, *a)

class WithMeta(metaclass=Meta):
    def __init__(self, v):
        self.v = v

class D(dict):
    def __init__(self, n):
        super().__init__(n=n)

class E(Exception):
    def __init__(self, code):
        super().__init__(code)
        self.code = code

class socket:                      # name collides with a native factory
    def __init__(self, v):
        self.v = v

class Boom:
    def __init__(self):
        raise ValueError("boom")

class Abstract(abc.ABC):
    def __init__(self):
        pass
    @abc.abstractmethod
    def f(self): ...

class Late:
    def __init__(self, a):
        self.a = a

def make(n):
    out = []
    for i in range(n):
        out.append(Plain(i, i + 1))
    return out

objs = make(5)
print([(o.a, o.b) for o in objs])
print([(c.a, c.b, c.c) for c in (Child(i) for i in range(3))])
w = WithNew(7); print(w.x, log)
log.clear(); m = WithMeta(4); print(m.v, log)
print(D(3), type(D(3)).__name__)
e = E(5); print(e.code, e.args, isinstance(e, Exception))
print(socket(9).v, type(socket(9)).__name__)
for i in range(3):
    try:
        Boom()
    except ValueError as ex:
        print("raised", ex)
try:
    Abstract()
except TypeError as ex:
    print("abstract", ex)
short = (1,)
try:
    Plain(*short)
except TypeError as ex:
    print("arity", ex)

# the cached plan must follow class mutation
l1 = [Late(i).a for i in range(3)]
def new_init(self, a):
    self.a = a * 10
Late.__init__ = new_init
l2 = [Late(i).a for i in range(3)]
Late.__init__ = lambda self, a: setattr(self, "a", -a)
l3 = [Late(i).a for i in range(3)]
print(l1, l2, l3)

class Later:
    def __init__(self):
        self.k = 1
a1 = Later()
Later.__new__ = lambda cls: log.append("late-new") or object.__new__(cls)
log.clear(); a2 = Later(); print(a1.k, a2.k, log)

# many distinct classes (cache slot reuse)
classes = [type("C%d" % i, (Plain,), {"tag": i}) for i in range(300)]
print(sum(c(1, 2).a + c.tag for c in classes))
print(sum(c(3, 4).b for c in classes))
