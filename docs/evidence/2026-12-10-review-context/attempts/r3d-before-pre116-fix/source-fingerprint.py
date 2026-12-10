from pathlib import Path
import hashlib,json,struct,subprocess
root=Path.cwd()
roots=['control-plane/Cargo.toml','control-plane/Cargo.lock','control-plane/crates','scripts','examples','docs/reference','docs/proposals/113','docs/proposals/113-versioned-review-findings-and-agent-context.md','docs/evidence/rollout-contract/p113']
skip={'__pycache__','target','node_modules','.pytest_cache','.mypy_cache','.ruff_cache','.DS_Store'}
h=hashlib.sha256(); entries=[]
def visit(p):
 if p.is_symlink(): raise RuntimeError('symlink '+str(p))
 if p.is_dir():
  for child in sorted(p.iterdir(),key=lambda x:x.name):
   if child.name==".chainworks" and not child.is_symlink() and child.is_dir(): continue
   if child.name not in skip: visit(child)
 elif p.is_file():
  data=p.read_bytes(); rel=str(p.relative_to(root)).encode()
  if len(data)>16*1024*1024: raise RuntimeError('oversize file')
  h.update(struct.pack('<Q',len(rel)));h.update(rel);h.update(struct.pack('<Q',len(data)));h.update(data)
  entries.append({'path':rel.decode(),'bytes':len(data),'sha256':hashlib.sha256(data).hexdigest()})
 else: raise RuntimeError('missing source '+str(p))
for rel in roots: visit(root/rel)
print(json.dumps({'head':subprocess.check_output(['git','rev-parse','HEAD'],text=True).strip(),'source_fingerprint':h.hexdigest(),'source_files':len(entries),'source_bytes':sum(x['bytes'] for x in entries),'proposal_sha256':hashlib.sha256((root/roots[-2]).read_bytes()).hexdigest(),'files':entries},indent=2))
