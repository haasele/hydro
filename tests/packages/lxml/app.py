from lxml import etree

xml = b"<root><item id='1'>A</item><item id='2'>B</item></root>"
root = etree.fromstring(xml)
print("tag", root.tag)
print("texts", [element.text for element in root.xpath("//item")])
print("string", root.xpath("string(//item[@id='2'])"))
print("count", root.xpath("count(//item)"))
print("attr", root.xpath("//item/@id"))
pretty = etree.tostring(root, pretty_print=True).decode()
print(pretty)
element = etree.Element("created")
element.set("id", "3")
element.text = "C"
root.append(element)
print("after", len(root), etree.tostring(root).decode())
