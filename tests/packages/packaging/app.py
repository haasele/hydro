from packaging.version import Version, parse, InvalidVersion
from packaging.specifiers import SpecifierSet
from packaging.requirements import Requirement
from packaging.markers import Marker
from packaging.utils import canonicalize_name, parse_wheel_filename

versions = [parse(v) for v in ["1.0", "1.0.1", "1.10", "2.0rc1"]]
print("sorted", [str(v) for v in sorted(versions)])
print("release", Version("1.2.3.4").release, Version("1.2.3.4").major, Version("1.2.3.4").micro)
print("pre", Version("2.0rc1").is_prerelease, Version("2.0").is_prerelease)
print("post", str(Version("1.0.post2")))
try:
    Version("not-a-version")
except InvalidVersion as exc:
    print("invalid", type(exc).__name__)

spec = SpecifierSet(">=1.0,<2.0")
print("contains", "1.5" in spec, "2.5" in spec, "2.0rc1" in spec)
print("filter", [str(v) for v in spec.filter(["0.9", "1.0", "1.5", "2.1"])])

req = Requirement("requests[security]>=2.0; python_version >= '3.8'")
print("req", req.name, sorted(req.extras), str(req.specifier), str(req.marker))
print("marker", Marker("sys_platform == 'linux'").evaluate({"sys_platform": "linux"}))
print("canonical", canonicalize_name("Zope.Interface"), canonicalize_name("typing_extensions"))

name, version, build, tags = parse_wheel_filename("pkg-1.0-1-py3-none-any.whl")
print("wheel", name, version, build, sorted(str(t) for t in tags))
