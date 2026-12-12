from annotated_types import Ge, Gt, Interval, Len, Le, Lt, MaxLen, MinLen, MultipleOf, Predicate

print("gt", Gt(5).gt)
print("interval", Interval(gt=0, lt=10))
length = Len(3)
print("lengths", MinLen(2).min_length, MaxLen(5).max_length, length.min_length, length.max_length)
print("bounds", Le(10).le, Lt(10).lt, Ge(0).ge)

multiple = MultipleOf(3)
print("multiple", multiple.multiple_of)

predicate = Predicate(lambda value: value % 2 == 0)
print("predicate", predicate.fn(4), predicate.fn(3))

print("repr", repr(Ge(1)))
