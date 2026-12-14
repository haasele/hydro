import argparse
import email.errors
import socket
import ssl
import urllib.error


def describe(host: str) -> str:
    return (
        socket.gethostname()
        + " "
        + host
        + " "
        + email.errors.MessageError.__name__
    )


def unused_network_probe() -> str:
    parser = argparse.ArgumentParser(prog="probe")
    ctx = ssl.create_default_context()
    smtplib = __import__("smtplib")
    subprocess = __import__("subprocess")
    email_utils = __import__("email.utils")
    urllib_parse = __import__("urllib.parse")
    request = __import__("urllib.request")
    return (
        parser.prog
        + str(ctx)
        + str(socket.SOCK_STREAM)
        + str(smtplib.SMTP_PORT)
        + subprocess.list2cmdline(["probe"])
        + str(email_utils.formatdate(0, usegmt=True))
        + urllib_parse.quote(host)
        + urllib.error.URLError.__name__
        + request.urlopen.__name__
    )
