"""`email.message`/`email.mime`/`email.utils`: deterministic behaviour probe.

Every header value, attachment and boundary is fixed so the serialized form is
byte-identical across runs; the oracle and Hydro must agree exactly.
"""

from email import encoders, policy
from email.header import Header
from email.message import EmailMessage, Message
from email.mime.base import MIMEBase
from email.mime.multipart import MIMEMultipart
from email.mime.text import MIMEText
from email.utils import (
    formataddr,
    formatdate,
    getaddresses,
    parseaddr,
    quote,
)


def show(label, value):
    print(label, "=", value)


# --- EmailMessage: headers, set_content, as_string/as_bytes -------------------
m = EmailMessage()
m["From"] = formataddr(("Ann Example", "ann@example.com"))
m["To"] = "bob@example.com"
m["Subject"] = "Plain hello"
m["X-Custom"] = "value"
m.set_content("hello body\n")

show("keys", list(m.keys()))
show("from", m["From"])
show("subject", m["Subject"])
show("content", m.get_content().strip())
show("type", m.get_content_type())
show("charset", m.get_content_charset())
show("len", len(m))
show("multipart", m.is_multipart())
show("as_string", m.as_string(policy=policy.default))
show("as_bytes_len", len(m.as_bytes(policy=policy.default)))
show("as_bytes_text", m.as_bytes(policy=policy.default).decode("ascii"))

# --- Non-ASCII headers (RFC 2047) --------------------------------------------
h = Header("Héllo wörld", "utf-8")
h.append("again", "utf-8")
show("header", h.encode())
show("header_str", str(h))

m2 = EmailMessage()
m2["Subject"] = Header("Héllo wörld", "utf-8").encode()
m2["From"] = "c@example.com"
m2.set_content("unicode body\n")
show("rfc2047_subject", m2["Subject"])
show("rfc2047_string", m2.as_string(policy=policy.default))

# --- MIMEText and MIMEMultipart with a base64 attachment ---------------------
text = MIMEText("part one\n", "plain", "utf-8")
show("mimetext_type", text.get_content_type())
show("mimetext_payload", text.get_payload())

outer = MIMEMultipart("mixed", boundary="=-hydro-boundary-=")
outer["From"] = "ann@example.com"
outer["To"] = "bob@example.com"
outer["Subject"] = Header("Héllo wörld", "utf-8").encode()
outer.attach(text)

attachment = MIMEBase("application", "octet-stream")
attachment.set_payload(b"\x00\x01hydro binary\xff")
encoders.encode_base64(attachment)
attachment["Content-Disposition"] = 'attachment; filename="data.bin"'
attachment["X-Part"] = "attachment"
outer.attach(attachment)

show("multipart_type", outer.get_content_type())
show("multipart_len", len(outer))
show("multipart_payloads", [part.get_content_type() for part in outer.get_payload()])
serialized = outer.as_string(policy=policy.default)
show("multipart_string", serialized)
show("attachment_b64", attachment.get_payload())

# --- Parsing back ------------------------------------------------------------
from email import message_from_bytes, message_from_string

parsed = message_from_string(serialized, policy=policy.default)
show("parsed_subject", parsed["Subject"])
show("parsed_parts", len(parsed.get_payload()))
show("parsed_first", parsed.get_payload()[0].get_content().strip())
show("parsed_attachment", parsed.get_payload()[1].get_payload(decode=True))

roundtrip = message_from_bytes(m.as_bytes(policy=policy.default), policy=policy.default)
show("roundtrip_subject", roundtrip["Subject"])
show("roundtrip_content", roundtrip.get_content().strip())

# --- email.utils formatting ---------------------------------------------------
show("parseaddr_name", parseaddr("Ann Example <ann@example.com>"))
show("parseaddr_bare", parseaddr("ann@example.com"))
show("parseaddr_bad", parseaddr("not an address"))
show("getaddresses", getaddresses(["a@example.com", "Bee <bee@example.com>"]))
show("formataddr_name", formataddr(("Ann Example", "ann@example.com")))
show("formataddr_bare", formataddr(("", "ann@example.com")))
show("quote", quote("héllo world"))
show("formatdate", formatdate(0, localtime=False, usegmt=True))

# --- Message basics ----------------------------------------------------------
basic = Message()
basic["X-Test"] = "1"
show("get_present", basic.get("X-Test"))
show("get_missing", basic.get("missing", "default"))
show("get_all", basic.get_all("X-Test"))
show("set_payload", basic.set_payload("body"))
show("payload", basic.get_payload())
show("class", basic.__class__.__name__)
