from trove_classifiers import classifiers, deprecated_classifiers

python_314 = sorted(
    name for name in classifiers
    if name.startswith("Programming Language :: Python :: 3.14")
)
print("count", len(classifiers) > 100)
print("python314", python_314)
print("has_mit", "License :: OSI Approved :: MIT License" in classifiers)
print("deprecated", "Framework :: Flask" in deprecated_classifiers or bool(deprecated_classifiers))
print("sorted_head", sorted(classifiers)[:3])
print("sorted_tail", sorted(classifiers)[-2:])
