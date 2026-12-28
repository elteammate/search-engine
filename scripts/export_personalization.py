"""Export an already-trained session pilot to a compact read-only serving bundle."""
import argparse
import hashlib
import html
import html.entities
import json
from pathlib import Path
import shutil
import struct
import sys

from catboost import CatBoostRanker

sys.path.insert(0,str(Path(__file__).resolve().parent/'ranking'))
from trees import export

ap=argparse.ArgumentParser()
ap.add_argument("query_pilot",type=Path)
ap.add_argument("category_pilot",type=Path)
ap.add_argument("snapshot",type=Path)
ap.add_argument("destination",type=Path)
args=ap.parse_args()
d,p,c=args.destination,args.query_pilot,args.category_pilot
assert d.is_dir() and not any(d.iterdir())
con={}
for k,base in [('history_queries',p),('history_plus_categories',c)]:
 report=json.load(open(base/'results.json'))[k]
 m=CatBoostRanker();m.load_model(str(base/(k+'.cbm')))
 names=report['feature_names']; assert names==m.feature_names_
 export(m,names,d/(k+'.json'));con[k+'_lambda']=report['lambda']
df=json.load(open(c/'category-df.json'))
files=sorted(c.glob('categories-*.jsonl'))
names=set(df['df']);docs=0
for f in files:
 for line in f.open():
  rec=json.loads(line);names.update(rec['categories']);docs+=1
names=sorted(names);keys={name:i for i,name in enumerate(names)}
with (d/'categories-dictionary.jsonl').open('w') as h:
 for name in names:
  h.write(json.dumps([name,df['df'].get(name,0)],ensure_ascii=False,separators=(',',':'))+'\n')
with (d/'category-docs.bin').open('wb') as h:
 h.write(b'SCATV1\x00\x00');h.write(struct.pack('<I',docs))
 seen=set()
 for f in files:
  for line in f.open():
   row=json.loads(line);i=row['id']; assert i not in seen;seen.add(i)
   cs=[keys[n] for n in row['categories']]
   assert len(cs)<65536
   h.write(struct.pack('<IBH',i,0 if row['wiki']=='enwiki' else 1,len(cs)))
   h.write(struct.pack('<'+'I'*len(cs),*cs))
manifest=args.snapshot/'manifest.json'
assert hashlib.sha256(manifest.read_bytes()).hexdigest()==json.load(open(c/'extraction-manifest.json'))['snapshot_manifest_sha256']
shutil.copyfile(manifest,d/'snapshot-manifest.json')
(d/'config.json').write_text(json.dumps(dict(version=1,train_docs=df['train_docs'],indexed_docs=docs,**con),indent=2))
(d/'html-entities.json').write_text(json.dumps({'names':html.entities.html5,'numeric':html._invalid_charrefs,'invalid':sorted(html._invalid_codepoints)},ensure_ascii=False,separators=(',',':')))
print('docs',docs,'categories',len(names),con)
