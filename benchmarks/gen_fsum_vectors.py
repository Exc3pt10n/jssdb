"""Generate exact-sum test vectors with CPython's math.fsum (correctly rounded)."""
import math, random, struct, sys
random.seed(20261230)
h = lambda x: struct.pack(">d", x).hex()
out = []
while len(out) < 600:
    n, span = random.randint(1, 40), random.choice([2, 60, 600, 1000])
    xs = [random.choice((-1, 1)) * math.ldexp(random.random(), random.randint(-span, span)) for _ in range(n)]
    if random.random() < 0.5:  # near-total cancellation
        xs += [-x * random.choice((1, 1, 1 + 2**-52)) for x in xs]
        random.shuffle(xs)
    try:
        s = math.fsum(xs)
    except OverflowError:
        continue
    out.append(" ".join(map(h, [s + 0.0] + xs)))
open(sys.argv[1], "w", newline="\n").write("\n".join(out) + "\n")
