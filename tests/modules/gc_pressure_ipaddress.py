import ipaddress
for n in range(200):
    a = ipaddress.ip_address("2001:db8::1")
    assert str(a) == "2001:db8::1", str(a)
print("ipaddress ok")
