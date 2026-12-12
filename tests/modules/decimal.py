from decimal import (
    Decimal, Context, localcontext, getcontext, InvalidOperation,
    DivisionByZero, DivisionUndefined, Overflow, ROUND_HALF_UP, ROUND_DOWN,
    ROUND_CEILING, ROUND_FLOOR,
)

print(Decimal("1.5"))
print(repr(Decimal("1.50")))
print(Decimal(3))
print(Decimal((0, (1, 2, 3), -2)))
print(Decimal("Infinity"), Decimal("-Infinity"), Decimal("NaN"))
print(Decimal("1.5") + Decimal("2.25"))
print(Decimal("1.5") - Decimal("2.25"))
print(Decimal("1.5") * Decimal("2"))
print(Decimal("1.5") / Decimal("2"))
print(Decimal("7") // Decimal("2"))
print(Decimal("7") % Decimal("2"))
print(Decimal("2") ** 10)
print(Decimal("-1.5").copy_abs(), Decimal("-1.5").copy_negate())
print(Decimal("3.7").to_integral_value())
print(Decimal("3.7").to_integral_value(rounding=ROUND_DOWN))
print(Decimal("3.14159").quantize(Decimal("0.01")))
print(Decimal("3.14159").quantize(Decimal("0.01"), rounding=ROUND_HALF_UP))
print(Decimal("123.456").quantize(Decimal("1E2"), rounding=ROUND_CEILING))
print(Decimal("123.456").quantize(Decimal("1E2"), rounding=ROUND_FLOOR))
print(Decimal("1.2300").normalize())
print(Decimal("0").normalize())
print(Decimal("1000").normalize())
print(Decimal("1.25").as_tuple())
print(Decimal("1.25").as_integer_ratio())
print(Decimal("4").sqrt())
print(Decimal("2").ln() if hasattr(Decimal("2"), "ln") else "no ln")
print(Decimal("2").log10())
print(Decimal("1.5") == Decimal("1.50"))
print(Decimal("1.5") < Decimal("2"))
print(Decimal("NaN") == Decimal("NaN"))
print(Decimal("NaN").is_nan(), Decimal("Infinity").is_infinite())
print(Decimal("1.5").is_finite())
print(Decimal("1.5").adjusted(), Decimal("1.5").as_tuple().exponent)
print(Decimal("-1.5").copy_sign(Decimal("2")))
print(Decimal("10").scaleb(2))
print(Decimal("10").compare(Decimal("20")))
print(Decimal("1.5").max(Decimal("2.5")), Decimal("1.5").min(Decimal("2.5")))
print(Decimal("1.5").fma(Decimal("2"), Decimal("3")))
print(float(Decimal("1.5")), int(Decimal("2.9")))
print(Decimal("1E+3"))
print(Decimal("0.000001"))

with localcontext() as ctx:
    ctx.prec = 4
    print(Decimal(1) / Decimal(3))
    ctx.rounding = ROUND_HALF_UP
    print(Decimal("2.5").quantize(Decimal("1")))
print(Decimal(1) / Decimal(3))
print(getcontext().prec)

try:
    Decimal("1") / Decimal("0")
except (DivisionByZero, DivisionUndefined) as exc:
    print(type(exc).__name__)
try:
    Decimal("0") / Decimal("0")
except InvalidOperation as exc:
    print(type(exc).__name__)
try:
    Decimal("abc")
except InvalidOperation as exc:
    print(type(exc).__name__)
try:
    Decimal("1.5").quantize(Decimal("0.1"), rounding=99)
except (InvalidOperation, TypeError) as exc:
    print(type(exc).__name__)
try:
    Decimal("1") + 1
except TypeError as exc:
    print(type(exc).__name__)
print(Decimal("1.5").compare_total(Decimal("1.50")))
print(Decimal("1.5").same_quantum(Decimal("1.50")))
print(Decimal("1.5").next_plus(), Decimal("1.5").next_minus())
