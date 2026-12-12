from email.message import EmailMessage
from email.parser import Parser
from email.header import Header
from email.utils import formataddr, parseaddr
from email import policy

m = EmailMessage()
m["Subject"] = "Hi"
m["From"] = "a@example.com"
m["To"] = "b@example.com"
m.set_content("hello\n")
print(m["Subject"], m["From"], m["To"])
print(m.get_content().strip())
print(m.get_content_type())
print(m.is_multipart())
print(m.get_content_charset())
print(len(m))
print(list(m.keys()))
print(m.as_string())
print(list(m.raw_items()) if hasattr(m, "raw_items") else "no raw")

parsed = Parser(policy=policy.default).parsestr(m.as_string())
print(parsed["Subject"], parsed.get_content().strip())
print(parsed.get_content_type(), parsed.is_multipart())
print(parsed.get_payload())

print(policy.default is not None)
print(policy.compat32 is not None)

h = Header("hello", "utf-8")
print(str(h))
h.append("world", "utf-8")
print(str(h))

print(parseaddr("A <a@b.com>"))
print(parseaddr("a@b.com"))
print(parseaddr("not an address"))
print(formataddr(("A", "a@b.com")))
print(formataddr(("", "a@b.com")))

from email.message import Message

msg = Message()
msg["X-Test"] = "1"
print(msg["X-Test"], msg.get("missing", "d"))
print(msg.get_all("X-Test"))
print(msg.set_payload("body"), msg.get_payload())
print(msg.__class__.__name__)

from email.mime.text import MIMEText

mime = MIMEText("text", "plain", "utf-8")
print(mime.get_content_type(), mime.get_payload())

from email import message_from_string

roundtrip = message_from_string(m.as_string(), policy=policy.default)
print(roundtrip["Subject"], roundtrip.get_content().strip())
print(EmailMessage.__name__, Header.__name__)
