import math

print(math.pi)
print(math.e)
print(math.tau)
print(math.inf, -math.inf)
print(math.isnan(math.nan), math.isinf(math.inf), math.isfinite(1.0))
print(math.floor(3.7), math.floor(-3.2), math.ceil(3.2), math.ceil(-3.7))
print(math.trunc(3.9), math.trunc(-3.9))
print(math.fabs(-4.5), math.copysign(3, -1))
print(math.gcd(12, 18), math.gcd(0, 5), math.gcd(-12, 18, 30))
print(math.lcm(4, 6), math.lcm(0, 5))
print(math.factorial(0), math.factorial(5), math.factorial(20))
print(math.isqrt(0), math.isqrt(15), math.isqrt(16))
print(math.comb(5, 2), math.comb(10, 0), math.comb(10, 10), math.comb(2, 5))
print(math.perm(5, 2), math.perm(5), math.perm(2, 5))
print(math.prod([1, 2, 3, 4]), math.prod([]), math.prod([2, 3], start=5))
print(math.dist([0, 0], [3, 4]))
print(math.hypot(3, 4), math.hypot(1, 2, 2))
print(math.pow(2, 10), math.pow(4, 0.5))
print(math.sqrt(16), math.sqrt(2))
print(math.exp(0), math.expm1(0))
print(math.log(1), math.log(math.e), math.log(8, 2))
print(math.log2(8), math.log10(1000), math.log1p(0))
print(math.sin(0), math.cos(0), math.tan(0))
print(math.asin(0), math.acos(1), math.atan(0), math.atan2(0, 1))
print(math.sinh(0), math.cosh(0), math.tanh(0))
print(math.asinh(0), math.acosh(1), math.atanh(0))
print(math.degrees(math.pi), math.radians(180))
print(math.fmod(7, 3), math.fmod(-7, 3))
print(math.modf(3.5), math.modf(-3.5))
print(math.frexp(8.0), math.frexp(0.5))
print(math.ldexp(0.5, 4))
print(math.isclose(1, 1.000000001), math.isclose(1, 1.1))
print(math.isclose(0.0, -0.0, abs_tol=0.0))
print(math.nextafter(1.0, 2.0))
print(math.ulp(1.0), math.ulp(0.0))
print(math.fsum([0.1] * 10))
print(math.sumprod([1, 2, 3], [4, 5, 6]))
print(math.trunc(2.5), math.floor(2.5), math.ceil(2.5))
for fn, args in [
    (math.sqrt, (-1,)),
    (math.log, (0,)),
    (math.log, (-1,)),
    (math.asin, (2,)),
    (math.factorial, (-1,)),
    (math.factorial, (3.0,)),
    (math.comb, (-1, 0)),
    (math.perm, (5, -1)),
    (math.isqrt, (-1,)),
]:
    try:
        fn(*args)
    except (ValueError, TypeError) as exc:
        print(type(exc).__name__, str(exc))
print(float("-inf") < 0, math.inf > 0)
print(math.gcd(0, 0), math.lcm(1, 1))
print(repr(math.nan) == repr(math.nan))
