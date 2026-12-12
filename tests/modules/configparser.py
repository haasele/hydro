import configparser
import io

cp = configparser.ConfigParser()
cp.read_string(
    "[DEFAULT]\n"
    "x = 1\n"
    "[sec]\n"
    "y = 2\n"
    "z = %(x)s\n"
    "flag = yes\n"
    "[other]\n"
    "value = hello\n"
)
print(cp.sections())
print(cp.defaults())
print(cp["sec"]["y"], cp["sec"]["z"])
print(cp.get("sec", "y"), cp.getint("sec", "y"), cp.getfloat("sec", "y"))
print(cp.getboolean("sec", "flag"))
print(cp.has_section("sec"), cp.has_section("missing"))
print(cp.has_option("sec", "y"), cp.has_option("sec", "missing"))
print(list(cp["sec"].keys()))
print(cp.options("sec"))
print(cp.items("sec"))
print(dict(cp["other"]))

out = io.StringIO()
cp.write(out)
print(repr(out.getvalue()))

cp.add_section("new")
cp.set("new", "a", "b")
print(cp.sections())
print(cp.get("new", "a"))
cp.remove_option("new", "a")
print(cp.has_option("new", "a"))
cp.remove_section("new")
print(cp.sections())

cp2 = configparser.ConfigParser()
cp2["d"] = {"k": "v"}
print(cp2["d"]["k"], cp2.sections())
print("d" in cp2)
print(cp2.default_section)

cp3 = configparser.ConfigParser(interpolation=None)
cp3.read_string("[s]\nv = %(x)s\n")
print(cp3["s"]["v"])

raw = configparser.RawConfigParser()
raw.read_string("[s]\nv = %(x)s\n")
print(raw["s"]["v"])

cp4 = configparser.ConfigParser()
cp4.read_string("[s]\nv = 1\n")
print(cp4.getint("s", "v"), cp4.getfloat("s", "v"))
print(cp4.get("s", "v", fallback="fb"))
print(cp4.get("s", "missing", fallback="fb"))

try:
    cp.get("sec", "missing")
except configparser.NoOptionError as exc:
    print(type(exc).__name__)
try:
    cp.get("missing", "x")
except configparser.NoSectionError as exc:
    print(type(exc).__name__)
try:
    cp["missing"]
except KeyError as exc:
    print(type(exc).__name__)
try:
    cp.getint("other", "value")
except ValueError as exc:
    print(type(exc).__name__)

cp5 = configparser.ConfigParser()
cp5.read_string("[s]\nv = 1\n")
cp5["s"]["v"] = "2"
print(cp5["s"]["v"])
print(configparser.ConfigParser.__name__, configparser.RawConfigParser.__name__)
print(configparser.DEFAULTSECT)
print(configparser.MAX_INTERPOLATION_DEPTH if hasattr(configparser, "MAX_INTERPOLATION_DEPTH") else "no max")
