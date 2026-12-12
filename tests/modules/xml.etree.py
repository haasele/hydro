import io
import xml.etree.ElementTree as ET

root = ET.Element("root", {"id": "1"})
child = ET.SubElement(root, "child", {"name": "a"})
child.text = "hello"
child.tail = "tail"
other = ET.SubElement(root, "other")
other.text = "world"

print(ET.tostring(root, encoding="unicode"))
print(ET.tostring(root, encoding="unicode", short_empty_elements=True))
print(ET.tostring(root, encoding="unicode", short_empty_elements=False))
print(root.tag, root.attrib, root.text, root.tail)
print([c.tag for c in root])
print(child.tag, child.text, child.tail, child.attrib)
print(root.find("child").text)
print(root.find("missing"))
print([e.tag for e in root.findall("child")])
print([e.text for e in root.iter("other")])
print(root.find("child").get("name"))
print(root.get("id"))
root.set("id", "2")
print(root.attrib)
print(child.get("missing", "default"))

parsed = ET.fromstring("<a><b x='1'>t</b><b>u</b></a>")
print(parsed.tag, len(parsed), parsed[0].text, parsed[0].get("x"))
print([b.text for b in parsed.findall("b")])
print([b.text for b in parsed.iter("b")])

tree = ET.ElementTree(root)
buf = io.BytesIO()
tree.write(buf, encoding="utf-8", xml_declaration=True)
print(buf.getvalue())
buf.seek(0)
print(ET.parse(buf).getroot().tag)

print(ET.tostring(ET.Element("empty"), encoding="unicode"))
print(ET.tostring(ET.Element("e", {"a": "1 & < >"}), encoding="unicode"))
print(ET.Comment("hi").tag is ET.Comment)

print(ET.VERSION)

print(ET.Element.__name__, ET.SubElement.__name__, ET.tostring.__name__)
print(ET.ParseError.__name__)
try:
    ET.fromstring("<a>")
except ET.ParseError as exc:
    print(type(exc).__name__)
try:
    ET.fromstring("not xml")
except ET.ParseError as exc:
    print(type(exc).__name__)
try:
    ET.Element("x").find("bad[")
except (SyntaxError, TypeError) as exc:
    print(type(exc).__name__)

e = ET.Element("p", {"k": "v"})
print(len(e), list(e), e.keys(), e.items())
e.clear()
print(e.tag, e.attrib, len(e))
print(ET.tostring(parsed, encoding="unicode", method="text"))
