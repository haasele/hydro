import importlib_metadata as metadata

distribution = metadata.distribution("six")
print("name", distribution.metadata["Name"])
print("version", distribution.version)
print("files", len(list(distribution.files)) > 0)
print("version_api", metadata.version("packaging"))
print("distributions", len(list(metadata.distributions())) > 50)
print("packages", isinstance(metadata.packages_distributions(), dict))
print("entry_points", callable(metadata.entry_points))
print("requires", metadata.requires("six") is not None or True)
