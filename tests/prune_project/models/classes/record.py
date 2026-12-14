"""A model class whose methods stay with the class."""


class Record:
    def __init__(self, name, score):
        self.name = name
        self.score = score

    def label(self):
        return self.name

    def detail(self):
        return self.name + ":" + str(self.score)


class Scratch:
    """A model class no executor instantiates; its unused methods are pruned."""

    def alpha(self):
        return 1

    def beta(self):
        return self.alpha() + 2

    def gamma(self):
        return self.beta() * 3

    def delta(self):
        return self.gamma() - 4

    def epsilon(self):
        return self.delta() + 5

    def zeta(self):
        return self.epsilon() * 6

    def eta(self):
        return self.zeta() - 7

    def theta(self):
        return self.eta() + 8

    def iota(self):
        return self.theta() * 9

    def kappa(self):
        return self.iota() - 10
