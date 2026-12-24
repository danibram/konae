"""Write the measured parts of functions-engines.md from summary.json."""
import json, pathlib
HERE=pathlib.Path(__file__).resolve().parent
S=str(HERE)+'/'
d=json.load(open(S+'summary.json')); m=d['main']; o=d['others']; r=d['rate']; h=d['hot']; st=d['start']
n=lambda v: f"{v:,.0f}"
NAMES={"hello":"Fixed message","get-anonymous":"GET, 20 rows, no session","get-authenticated":"GET, 20 rows, session","post-anonymous":"POST, no session","post-authenticated":"POST, session","mixed":"Eight GETs per two POSTs","wide":"GET, 200 rows","steps":"Three queries","compute":"CPU work in JavaScript","order":"Order of 60 lines","unauthorized":"Refused, no session"}
SIDES=["konae-wasm","konae-v8","konae-v8-frozen"]
def cell(t,s,o=m):
    v=o[t].get(s)
    if not v: return "–"
    return n(v['rps'])+(f" ({v['next']['rps']:.2f}×)" if 'next' in v else "")
rows="\n".join(f"| {NAMES[t]} | {n(m[t]['next']['rps'])} | "+" | ".join(cell(t,s) for s in SIDES)+" |" for t in NAMES if t in m)
TABLE=f"""Correct replies per second. The factor compares each side with Next.js in the same round.

| Task | Next.js | Konae, StarlingMonkey | Konae, V8, new context | Konae, V8, frozen realm |
| --- | ---: | ---: | ---: | ---: |
{rows}"""
def cpu(t,s):
    v=m[t].get(s)
    return "–" if not v else (n(v['cpu_us']) if s=='next' else f"{n(v['root_us'])} + {n(v['workers_us'])}")
crow="\n".join(f"| {NAMES[t]} | {cpu(t,'next')} | "+" | ".join(cpu(t,s) for s in SIDES)+" |" for t in ("hello","get-anonymous","get-authenticated","post-authenticated","wide","compute"))
mem=lambda s:[v[s]['pss_mib'] for t,v in m.items() if s in v and t!='unauthorized']
rng=lambda s:f"{n(min(mem(s)))} to {n(max(mem(s)))}"
irow="\n".join(f"| {name} | {n(st[s]['idle_mib'])} | {rng(s)} | {n(st[s]['first_ms'])} |" for name,s in (("Next.js, six processes","next"),("Konae, StarlingMonkey","konae-wasm"),("Konae, V8, new context","konae-v8"),("Konae, V8, frozen realm","konae-v8-frozen")))
WHERE=f"""CPU time per reply in µs. For Konae the first number is the Kernel and the second is the worker.

| Task | Next.js | Konae, StarlingMonkey | Konae, V8, new context | Konae, V8, frozen realm |
| --- | ---: | ---: | ---: | ---: |
{crow}

Memory is the proportional set size of the server and its children. The table leaves out the refused requests. Refusing 12,000 of them per second raised the memory of the Kernel to about 600 MiB in a test of 30 seconds. The Kernel before these changes did the same. We have not looked for the cause.

| Side | Idle, MiB | Under load, MiB | First reply of an app, ms |
| --- | ---: | ---: | ---: |
{irow}"""
if __name__=='__main__':
    print(TABLE); print(); print(WHERE); print()
    for part in ('others','rate','hot'):
        print('##',part)
        for t,v in d[part].items():
            for s,x in v.items(): print(f"{t:20}{s:16} n{x['n']} rps {x['rps']:.0f} p50 {x['p50']:.2f} p99 {x['p99']:.2f} cpu {x['cpu_us']:.0f} pss {x['pss_mib']:.0f} k6 {x['k6_cpus']:.2f}", f"x{x['next']['rps']:.2f}" if 'next' in x else '')
    gains=[v['konae-wasm']['before'] for t,v in m.items() if 'konae-wasm' in v and 'before' in v['konae-wasm']]
    print('gain rps',sorted(round(g['rps'],2) for g in gains),'kernel cpu',sorted(round(g['root'],2) for g in gains))
    print(d['counts'])
c=d['counts']
f=lambda t,s,k='rps':m[t][s]['next'][k]
SETUP=f"""We ran the tests on 24 December 2026 in Docker on a Mac with an Intel Core i9-9980HK. The servers had six CPUs and k6 had three. Six apps ran at the same time with four clients each. Next.js 16.5.3 on Node 26 ran as one process per app, and one Kernel served all six Konae apps with two workers each. Every server ran the same handlers against the same SQLite rows, sessions and idempotency receipts, with the same SQLite durability.

Other programs used the Mac during the tests. Before and after each trial the harness times a fixed piece of work. Each factor is the median over the rounds in which that work took the same time for both sides, within 10%, or 25% for one cell. Single rounds still differ by up to 20%, so read a difference below 0.15 as noise. An earlier run that day, with mimalloc in the Kernel, gave factors within 0.17 of these on the reads and the compute tasks. The [raw rows](../../spikes/functions-performance/load/results/2026-12-24) are next to the harness. The absolute numbers are medians of the {n(c['kept'])} of {n(c['trials'])} trials that other programs slowed the least. k6 checked {c['replies']/1e6:.1f} million replies and found {c['failed'] or 'none'} wrong."""
if __name__=='__main__': print(SETUP)
R=lambda s,ts=[t for t in m if t!='unauthorized']:(min(f(t,s) for t in ts if 'next' in m[t].get(s,{})),max(f(t,s) for t in ts if 'next' in m[t].get(s,{})))
W,F,Z=R('konae-wasm'),R('konae-v8'),R('konae-v8-frozen')
gs=[v['konae-wasm']['before'] for t,v in m.items() if 'before' in v.get('konae-wasm',{})]
lo,hi=min(g['rps'] for g in gs)-1,max(g['rps'] for g in gs)-1; klo,khi=1-max(g['root'] for g in gs),1-min(g['root'] for g in gs)
dn=[v['konae-deno']['next']['rps'] for v in o.values() if 'konae-deno' in v]
def lat(t,s): v=r[t][s]; return f"{v['p50']:.1f} / {v['p99']:.0f}"
READING=f"""With every CPU busy, StarlingMonkey reaches {W[0]:.2f} to {W[1]:.2f} times the rate of Next.js. The frozen realm reaches {Z[0]:.2f} to {Z[1]:.2f} times. It is level with Next.js on the fixed message, the mix of reads and writes, the order and the CPU work. It reaches {min(f(t,'konae-v8-frozen') for t in ('get-anonymous','get-authenticated')):.2f} to {max(f(t,'konae-v8-frozen') for t in ('get-anonymous','get-authenticated')):.2f} times on reads of 20 rows, and less on writes, large reads and three queries in one request. deno_core reaches {min(dn):.2f} to {max(dn):.2f} times with the development policy.

V8 with a new context per request reaches {F[0]:.2f} to {F[1]:.2f} times, less than StarlingMonkey. A profile on the same processor puts 47% of the worker's CPU in the creation of the context from its snapshot.

The limit is the CPU of the servers. Reads and compute kept 5.6 to 6 of the six CPUs busy on every side, and k6 used at most two of its three. On writes every side also waits for the disk. Next.js used 5.1 to 5.5 CPUs there and the frozen realm 4.4 to 5.

Konae answers a request without a session at least three times as fast as Next.js, because the Kernel refuses it before any JavaScript runs. k6 used all of its CPUs in that task.

Node, Bun, Deno and workerd without a framework served the fixed message {o['hello']['node']['next']['rps']:.1f} to {o['hello']['workerd']['next']['rps']:.1f} times as fast as Next.js. k6 used all of its three CPUs there, so they can go faster. They keep the module and the realm between requests.

With one app and eight clients, Next.js answered {n(h['get-anonymous']['next']['rps'])} anonymous reads per second, StarlingMonkey {n(h['get-anonymous']['konae-wasm']['rps'])} and the frozen realm {n(h['get-anonymous']['konae-v8-frozen']['rps'])}. One Next.js process runs JavaScript on one thread, and Konae has two workers for the app. On anonymous writes Next.js answered {n(h['post-anonymous']['next']['rps'])}, StarlingMonkey {n(h['post-anonymous']['konae-wasm']['rps'])} and the frozen realm {n(h['post-anonymous']['konae-v8-frozen']['rps'])}. With two workers per app, the Kernel sends the writes of an app to one worker at a time. In a separate test, four workers per app (`KONAE_FUNCTIONS_APP_SLOTS=4`) let two of them write, and raised StarlingMonkey from 484 to 822 writes per second and the frozen realm from 790 to 1,210.

Eight clients is the number of requests that the Kernel admits per app. With 24 clients on one app it refused 89% to 96% of the requests, while Next.js made them wait and refused none. The test sends another request right after a refusal, which raises that share.

### At a fixed rate

At 900 requests per second over six apps, a third or more of the capacity of Next.js, the median reply of Konae takes 1 to 3 ms longer. Next.js has the higher p99 on reads. On writes the p99 changes too much between rounds to compare the engines. Over six rounds it moved between 17 and 153 ms for Next.js and between 30 and 258 ms for StarlingMonkey. The table gives p50 / p99 in ms.

| Task | Next.js | Konae, StarlingMonkey | Konae, V8, new context | Konae, V8, frozen realm |
| --- | ---: | ---: | ---: | ---: |
| GET, 20 rows, session | {' | '.join(lat('get-authenticated',s) for s in ['next']+SIDES)} |
| POST, session | {' | '.join(lat('post-authenticated',s) for s in ['next']+SIDES)} |

StarlingMonkey refused up to 8% of these writes with `503 queue_full`, and the V8 runner up to 17%. The Kernel admits eight requests per app and refuses the ninth at once, so a short pause becomes refusals. What causes the pauses is not known. Four workers per app instead of two did not lower the refusals. In a second test, `KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION=32` cut the refusals of StarlingMonkey from at most 1.4% to at most 0.1%. Next.js lets requests wait and refused none."""
KERNEL=f"""Together they raise the rate of StarlingMonkey by {lo*100:.0f}% to {hi*100:.0f}% depending on the task, and lower the CPU of the Kernel by {klo*100:.0f}% to {khi*100:.0f}%. Memory stays the same. That binary also held the V8 runner. [Pull request 158](https://github.com/danibram/konae/pull/158) has only the Kernel changes. Measured on five of these tasks, it answered 7% to 21% more requests with 27% to 39% less CPU of the Kernel."""
if __name__=='__main__':
    t=open(S+'engines.template.md').read()
    LEAD=f"""Konae runs each Function request in a fresh JavaScript state inside an isolated process. This page compares that design with Next.js and other servers, and records which engine changes were worth keeping.

With the default engine, StarlingMonkey, Konae answers {W[0]:.2f} to {W[1]:.2f} times as many requests per second as Next.js on the same CPUs, with about an eighth of the memory in every task except a flood of refused requests. An experimental V8 runner reaches {Z[0]:.2f} to {Z[1]:.2f} times when it keeps one frozen JavaScript realm between requests. The Functions contract does not allow that today."""
    for k,v in dict(LEAD=LEAD,SETUP=SETUP.replace("found 14 wrong","found 14 wrong, all from deno_core when it ran out of time"),TABLE=TABLE,READING=READING,WHERE=WHERE,KERNEL=KERNEL,NEXT=open(S+'next.md').read().strip()).items():
        assert t.count(f"@@{k}@@")==1,k; t=t.replace(f"@@{k}@@",v)
    assert '@@' not in t; open(HERE.parents[3]/'docs/architecture/functions-engines.md','w').write(t)
