import statistics as st

print(st.mean([1, 2, 3, 4]))
print(st.mean([1, 2, 3]))
print(st.mean([2.5, 3.5]))
print(st.fmean([1, 2, 3, 4]))
print(st.geometric_mean([1, 4, 16]))
print(st.harmonic_mean([1, 2, 4]))
print(st.median([1, 3, 2]))
print(st.median([1, 2, 3, 4]))
print(st.median_low([1, 2, 3, 4]))
print(st.median_high([1, 2, 3, 4]))
print(st.mode([1, 2, 2, 3]))
print(st.multimode([1, 1, 2, 2, 3]))
print(st.pstdev([1, 2, 3, 4]))
print(st.pvariance([1, 2, 3, 4]))
print(st.stdev([2, 4, 4, 4, 5, 5, 7, 9]))
print(st.variance([2, 4, 4, 4, 5, 5, 7, 9]))
print(st.quantiles([1, 2, 3, 4, 5], n=4))
print(st.quantiles([1, 2, 3, 4, 5], n=2, method="inclusive"))
print(st.quantiles([1, 2, 3, 4], n=2, method="exclusive"))
print(st.linear_regression([1, 2, 3], [2, 4, 6]))
print(st.correlation([1, 2, 3], [2, 4, 6]))
print(st.covariance([1, 2, 3], [2, 4, 6]))
print(st.median_grouped([1, 2, 2, 3, 4, 4, 4, 4, 4, 5]))
print(st.median_grouped([1, 2, 3], interval=2))

for fn, data in [
    (st.mean, []),
    (st.median, []),
    (st.mode, []),
    (st.stdev, [1]),
    (st.pstdev, []),
]:
    try:
        fn(data)
    except st.StatisticsError as exc:
        print(type(exc).__name__, str(exc))
try:
    st.quantiles([1, 2], n=0)
except ValueError as exc:
    print(type(exc).__name__)
try:
    st.quantiles([1, 2], n=1, method="nope")
except ValueError as exc:
    print(type(exc).__name__)
print(st.mean(range(10)))
print(st.fmean(range(5)))
print(st.median([]) if False else "skip")
