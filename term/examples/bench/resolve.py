"""usage: python resolve.py bench.exe samples.txt [top]  -- self time by function via addr2line"""
import subprocess, sys, collections
exe, samples = sys.argv[1], sys.argv[2]
top = int(sys.argv[3]) if len(sys.argv) > 3 else 30
lines = [l.strip() for l in open(samples) if l.strip()]
rvas = [int(l, 16) if not l.startswith("[") else l for l in lines]
# image base of the exe
dump = subprocess.run(["objdump", "-p", exe], capture_output=True, text=True).stdout
base = next(int(l.split()[1], 16) for l in dump.splitlines() if l.startswith("ImageBase"))
uniq = sorted(set(r for r in rvas if isinstance(r, int)))
if not rvas:
    sys.exit("no samples")
out = [] if not uniq else subprocess.run(["addr2line", "-a", "-f", "-C", "-i", "-e", exe] + [hex(base + r) for r in uniq],
                     capture_output=True, text=True).stdout.splitlines()
res, cur, k = {}, None, 0
for line in out:
    if line.startswith("0x") and ":" not in line:
        cur = int(line, 16) - base
        res[cur] = []
        k = 0
    else:
        if k % 2 == 0:
            res[cur].append(line)
        k += 1
inner, outer = collections.Counter(), collections.Counter()
for r in rvas:
    if isinstance(r, str):
        inner[r] += 1
        outer[r] += 1
        continue
    f = res[r]
    inner[f[0]] += 1
    outer[f[-1]] += 1
n = len(rvas)
for title, c in (("self (innermost inlined fn)", inner), ("by outermost fn (inclusive of inlines)", outer)):
    print(f"--- {title}, {n} samples")
    for k, v in c.most_common(top):
        print(f"{v * 100 / n:5.1f}%  {k[:140]}")
