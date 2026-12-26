# Daemon-backed note store for `vulcan lsp` (Roadmap 9.40.5)

Date: 2026-12-26. Question: should `vulcan lsp` read notes through the daemon when `[client] route`
is `daemon` or `auto` and the daemon hosts the vault (client routing, 10.5, is done), falling back to
direct reads?

**Conclusion: no, not now.** A loopback round trip to the daemon costs about as much as an entire
LSP request answered in process, so routing cannot make the editor faster, and the editor needs
answers over unsaved buffers that the daemon cannot see. The box stays open with this note.

## Method

- Release build of `b3c96937` on an 8-core sprite (Linux 6.1), an isolated `HOME`.
- A generated vault: 2,000 notes in 20 folders, each with frontmatter, 15 paragraphs with tags, six
  wikilinks to random notes, and two headings; a Git repository, registered with `--no-sync`.
- `vulcan daemon start --detach` hosting it; the daemon holds index ownership and the LSP follows
  (`vulcan/status` reported `watcher: following`).
- Daemon reads: `POST /bench/ops/note`, the routed single-note read the CLI uses, with a new TCP
  connection per request as the CLI client opens one, for `backlinks` (the counterpart of
  `textDocument/references`) and `info`, with and without the freshness barrier (`refresh`).
- LSP reads: `vulcan lsp` over stdio with 40 open notes, timed from writing the request to reading
  its answer, so the times include JSON-RPC framing both ways. 200 requests each after five warm-up
  requests; "after index change" appends a line to a note on disk, waits 1.5 s for the daemon's scan
  to reach the LSP through the scan journal, then times the next request.

## Results (median / p90)

| Read | Median | p90 |
| --- | --- | --- |
| daemon `note backlinks`, no barrier | 1.87 ms | 2.34 ms |
| daemon `note backlinks`, fresh | 1.88 ms | 2.30 ms |
| daemon `note info`, no barrier | 5.69 ms | 6.93 ms |
| daemon `note info`, fresh | 6.09 ms | 6.88 ms |
| LSP `textDocument/definition` | 1.27 ms | 1.45 ms |
| LSP `textDocument/hover` | 2.33 ms | 3.59 ms |
| LSP `textDocument/references` | 2.83 ms | 3.30 ms |
| LSP `textDocument/completion` | 4.65 ms | 5.78 ms |
| LSP `definition`, first request after an index change | 2.21 ms | 2.53 ms |
| LSP `definition`, second request after an index change | 1.57 ms | 1.94 ms |

A second run differed by under 0.3 ms everywhere.

## Reading

- The cheapest routed read (backlinks, about 1.9 ms) costs more than a whole `definition` request
  and two thirds of a whole `references` request, both measured with their stdio transport. The
  in-process SQLite work a routed store would replace is a fraction of those totals, so routing
  would add latency, not remove it.
- The cost that a resident index could save, rebuilding vault identities and the resolver after
  the store clock advances, is about 0.6–1 ms on the first request after a change, less than one
  round trip.
- The ready list's estimate, "about 8 ms per direct read", matches the order of a cold CLI read:
  `vulcan --refresh off note backlinks` in a new process took 12.7 ms median here, mostly process
  start and opening the cache. The LSP is a warm process that keeps its connection, identities, and
  resolver, so the routing gain the CLI gets (no cold start, no refresh of its own) does not apply.
- Most editor answers merge the cache with open, unsaved buffers (diagnostics, completion,
  definition from the overlay). The daemon only knows saved files, so a routed store could serve
  only the closed-note parts and would still need the local cache for the rest.
- The LSP already shares the daemon's index: it follows the index owner through the scan journal
  instead of scanning, which was the real cost of running beside a daemon.

## When to revisit

If a vault grows to where a warm in-process read takes well over the ~2 ms round trip (for example
backlinks of a hub note with tens of thousands of references), or if the editor should run against
a vault whose cache lives only on another machine (a remote daemon), routing becomes worth its
cost. The second case is part of the web app and remote catalog work, not this box.

## Script

The benchmark, run with `HOME` and the `XDG_*` variables pointing at a scratch directory and `V` at
the binary (`python3 bench.py 200`):

```python
import json, subprocess, time, http.client, statistics, os, sys
V=os.environ['V']; root='/tmp/lspbench/vault'
state=os.environ['XDG_STATE_HOME']+'/vulcan/daemon'
cred=json.load(open(state+'/companion-credential.json'))
rt=json.load(open(state+'/runtime.json'))
host,port=rt['bind'].rsplit(':',1)
N=int(sys.argv[1]) if len(sys.argv)>1 else 200
notes=[f"area{i%20}/note{i}.md" for i in range(0,2000,7)]

def stats(name, xs):
    xs=sorted(xs); print(f"{name:40s} n={len(xs)} median={statistics.median(xs)*1000:.2f}ms p90={xs[int(len(xs)*.9)]*1000:.2f}ms mean={statistics.mean(xs)*1000:.2f}ms")

# daemon routed reads (fresh TCP connection per request, as the CLI client does)
def routed(op, body):
    data=json.dumps(body).encode()
    t=time.perf_counter()
    c=http.client.HTTPConnection(host,int(port),timeout=30)
    c.request('POST',f'/bench/ops/{op}',body=data,headers={'Authorization':'Bearer '+cred['token'],'Vulcan-Protocol-Version':'1','Content-Type':'application/json','Connection':'close'})
    r=c.getresponse(); payload=r.read(); c.close()
    dt=time.perf_counter()-t
    assert r.status==200,(r.status,payload[:300])
    return dt
nr=lambda kind,note,fresh:{'request':{'read':kind,'note':note},'permissions':None,'refresh':fresh}
for _ in range(5): routed('note',nr('backlinks',notes[0],True))
for fresh in (False,True):
    stats(f'daemon note backlinks refresh={fresh}', [routed('note',nr('backlinks',notes[i%len(notes)],fresh)) for i in range(N)])
    stats(f'daemon note info refresh={fresh}', [routed('note',nr('info',notes[i%len(notes)],fresh)) for i in range(N)])

# LSP over stdio
p=subprocess.Popen([V,'lsp','--root',root],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL)
mid=0
def send(msg):
    b=json.dumps(msg).encode(); p.stdin.write(b'Content-Length: %d\r\n\r\n'%len(b)+b); p.stdin.flush()
def recv():
    h=b''
    while not h.endswith(b'\r\n\r\n'): h+=p.stdout.read(1)
    n=int([l for l in h.split(b'\r\n') if l.lower().startswith(b'content-length')][0].split(b':')[1])
    return json.loads(p.stdout.read(n))
def request(method, params):
    global mid; mid+=1; my=mid
    t=time.perf_counter(); send({'jsonrpc':'2.0','id':my,'method':method,'params':params})
    while True:
        m=recv()
        if m.get('id')==my and 'method' not in m:
            return time.perf_counter()-t, m
        if 'method' in m and 'id' in m:  # server request
            send({'jsonrpc':'2.0','id':m['id'],'result':None})
uri=lambda path: 'file://'+root+'/'+path
request('initialize',{'processId':None,'rootUri':'file://'+root,'capabilities':{}})
send({'jsonrpc':'2.0','method':'initialized','params':{}})
docs={}
for path in notes[:40]:
    text=open(root+'/'+path).read(); docs[path]=text
    send({'jsonrpc':'2.0','method':'textDocument/didOpen','params':{'textDocument':{'uri':uri(path),'languageId':'markdown','version':1,'text':text}}})
time.sleep(2)
def link_pos(text):
    lines=text.split('\n')
    for ln,l in enumerate(lines):
        if '[[' in l: return {'line':ln,'character':l.index('[[')+3}
open_paths=list(docs)
for _ in range(5): request('textDocument/references',{'textDocument':{'uri':uri(open_paths[0])},'position':{'line':4,'character':2},'context':{'includeDeclaration':False}})
def series(method, mk):
    out=[]
    for i in range(N):
        path=open_paths[i%len(open_paths)]
        dt,m=request(method, mk(path))
        if 'error' in m and m['error'].get('code')!=-32801: raise SystemExit((method,m))
        out.append(dt)
    stats('lsp '+method,out)
dt,m=request('vulcan/status',{}); print('status',m.get('result'))
series('textDocument/references', lambda path:{'textDocument':{'uri':uri(path)},'position':{'line':4,'character':2},'context':{'includeDeclaration':False}})
series('textDocument/definition', lambda path:{'textDocument':{'uri':uri(path)},'position':link_pos(docs[path])})
series('textDocument/hover', lambda path:{'textDocument':{'uri':uri(path)},'position':link_pos(docs[path])})
series('textDocument/completion', lambda path:{'textDocument':{'uri':uri(path)},'position':link_pos(docs[path])})
after=[]; steady=[]
for k in range(20):
    target=f'area5/note{1005 if k%2 else 1025}.md'
    with open(root+'/'+target,'a') as f: f.write(f'\nEdit {k} [[note{k}]]\n')
    time.sleep(1.5)
    path=open_paths[k%len(open_paths)]
    dt,m=request('textDocument/definition',{'textDocument':{'uri':uri(path)},'position':link_pos(docs[path])}); after.append(dt)
    dt,m=request('textDocument/definition',{'textDocument':{'uri':uri(path)},'position':link_pos(docs[path])}); steady.append(dt)
stats('lsp definition, first after index change',after)
stats('lsp definition, second after index change',steady)
request('shutdown',None); send({'jsonrpc':'2.0','method':'exit'}); p.wait(timeout=10)
```
