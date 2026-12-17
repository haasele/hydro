"""select.poll keeps its registrations intact while other threads collect garbage."""
import os, select, threading, time
stop = False
def churn():
    while not stop:
        x = [[i, i + 1] for i in range(2000)]
        d = {}
        for i in range(500): d[str(i)] = [i]
        time.sleep(0.0005)
def main():
    pipes = [os.pipe() for _ in range(6)]
    bad = 0
    t0 = time.time()
    n = 0
    while time.time() - t0 < 3:
        p = select.poll()
        for r, w in pipes:
            p.register(r, select.POLLIN)
        # allocate between register and poll to trigger collections
        junk = [[j, j] for j in range(300)]
        got = p.poll(0)
        n += 1
        os.write(pipes[3][1], b"x")
        got = p.poll(1000)
        os.read(pipes[3][0], 1)
        if [fd for fd, ev in got] != [pipes[3][0]]:
            bad += 1
            if bad < 4: print("BAD", got, [r for r, w in pipes], flush=True)
    print("iterations", n, "bad", bad)
th = [threading.Thread(target=churn) for _ in range(3)]
for t in th: t.start()
main()
stop = True
for t in th: t.join()
