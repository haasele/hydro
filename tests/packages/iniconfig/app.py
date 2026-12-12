import iniconfig

config = iniconfig.IniConfig(
    "demo.cfg",
    "[server]\nhost = localhost\nport = 8080\n\n[flags]\ndebug = true\nretries = 3\n",
)
print("sections", sorted(config.sections))
print("host", config["server"]["host"])
print("port", int(config["server"]["port"]))
print("debug", config["flags"]["debug"] == "true")
print("keys", sorted(config["server"]))
config["server"]["host"] = "example.org"
print("updated", config["server"]["host"])
