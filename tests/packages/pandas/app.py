import pandas as pd

frame = pd.DataFrame(
    {
        "group": ["a", "b", "a", "b"],
        "x": [1, 2, 3, 4],
        "y": [10, 20, 30, 40],
    }
)
print("sum")
print(frame.groupby("group").sum().to_string())
print("merge")
print(frame.merge(pd.DataFrame({"group": ["a", "b"], "z": [5, 6]}), on="group").to_string())
print("pivot")
print(frame.pivot_table(index="group", values=["x", "y"], aggfunc="mean").to_string())
print("describe")
print(frame["x"].describe().to_string())
print("filter", frame[frame["x"] > 2]["x"].tolist())
print("sort", frame.sort_values("y", ascending=False)["x"].tolist())
