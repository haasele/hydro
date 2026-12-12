import io
import logging

logger = logging.getLogger("module-test")
logger.handlers[:] = []
logger.setLevel(logging.DEBUG)
logger.propagate = False
stream = io.StringIO()
handler = logging.StreamHandler(stream)
handler.setFormatter(logging.Formatter("%(levelname)s:%(name)s:%(message)s"))
logger.addHandler(handler)
logger.debug("d")
logger.info("i")
logger.warning("w")
logger.error("e")
logger.critical("c")
print(repr(stream.getvalue()))
print(logger.level, logger.name, logger.propagate)

print(logging.getLevelName(10), logging.getLevelName("INFO"), logging.getLevelName(99))
print(logging.INFO, logging.DEBUG, logging.WARNING, logging.ERROR, logging.CRITICAL, logging.NOTSET)
print(logging.WARNING > logging.INFO)

record = logging.LogRecord("n", logging.INFO, "path.py", 1, "msg %s", ("x",), None)
print(record.getMessage(), record.levelname, record.name, record.levelno)
print(record.args)

logger.setLevel(logging.WARNING)
stream.seek(0)
stream.truncate()
logger.debug("hidden")
logger.warning("shown")
print(repr(stream.getvalue()))

formatter = logging.Formatter("%(message)s")
print(formatter.format(record))
filter_obj = logging.Filter("module-test")
print(filter_obj.filter(record))
print(logging.lastResort is not None)
print(logging.disable(logging.NOTSET) is None)
print(logging.addLevelName(25, "NOTICE"), logging.getLevelName(25))
print(logging.root.name, logging.root.level)
print(logging.raiseExceptions in (True, False))
print(logging.Formatter("%(asctime)s", datefmt="%Y").format(record) if False else "skip asctime")

stream2 = io.StringIO()
handler2 = logging.StreamHandler(stream2)
handler2.setLevel(logging.ERROR)
logger.addHandler(handler2)
logger.setLevel(logging.DEBUG)
stream.seek(0)
stream.truncate()
logger.warning("both")
logger.error("both")
print(repr(stream.getvalue()))
print(repr(stream2.getvalue()))
print(len(logger.handlers))

logger.removeHandler(handler2)
handler2.close()
print(len(logger.handlers))

try:
    logging.Formatter("%(missing)s").format(record)
except Exception as exc:
    print(type(exc).__name__)
print(logging.Formatter("%(message)10s").format(record))
print(logging.Formatter("%(levelname)-8s|").format(record))
print(logging.LogRecord("n", logging.ERROR, "p", 2, "raw", (), None).getMessage())
