import os

import psutil

process = psutil.Process(os.getpid())
print("pid", process.pid == os.getpid())
print("running", process.is_running())
print("cpu_user", process.cpu_times().user >= 0)
print("rss", process.memory_info().rss > 0)
print("threads", process.num_threads() >= 1)
print("cpu_count", psutil.cpu_count() > 0)
print("virtual", psutil.virtual_memory().total > 0)
print("disk", psutil.disk_usage("/").total > 0)
print("children", isinstance(process.children(), list))
