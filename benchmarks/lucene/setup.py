#!/usr/bin/env python3
"""Build a relocatable Linux bundle using a locally installed JDK 21+. No sudo."""
import argparse, hashlib, json, pathlib, shutil, subprocess, urllib.request
VERSION = '10.5.2'
SHA512 = '17933b67509bc271d255e9a8e5c9fff6100653c94bd4d6040fdf6779a17f4f247a15da125578ff3146c0d3c2eeb0dde4a0a44e4395a6f9986ee9689e7b6f5610'
p=argparse.ArgumentParser();p.add_argument('destination');a=p.parse_args()
root=pathlib.Path(a.destination).resolve();root.mkdir(parents=True,exist_ok=True)
jar=root/f'lucene-core-{VERSION}.jar'
if not jar.exists():
    with urllib.request.urlopen(f'https://repo.maven.apache.org/maven2/org/apache/lucene/lucene-core/{VERSION}/{jar.name}', timeout=60) as r:
        data=r.read()
    if hashlib.sha512(data).hexdigest()!=SHA512: raise SystemExit('Lucene checksum mismatch')
    jar.write_bytes(data)
if hashlib.sha512(jar.read_bytes()).hexdigest()!=SHA512: raise SystemExit('Lucene checksum mismatch')
if not (root/'runtime').exists():
    subprocess.run(['jlink','--add-modules','java.base,java.logging,java.management,jdk.management,jdk.unsupported,jdk.incubator.vector,jdk.compiler','--output',str(root/'runtime'),'--no-header-files','--no-man-pages'],check=True)
shutil.copyfile(pathlib.Path(__file__).with_name('LuceneBench.java'),root/'LuceneBench.java')
shutil.copyfile(pathlib.Path(__file__).with_name('queries.tsv'),root/'queries.tsv')
(root/'classes').mkdir(exist_ok=True)
subprocess.run([str(root/'runtime/bin/javac'),'-cp',str(jar),'-d',str(root/'classes'),str(root/'LuceneBench.java')],check=True)
# A tiny JNI helper pins each query thread on Linux; Lucene and JVM stay unmodified.
javac=shutil.which('javac')
if javac is None: raise SystemExit('A full JDK is required for JNI headers')
jdk=pathlib.Path(javac).resolve().parent.parent
affinity_source=pathlib.Path(__file__).with_name('affinity.c')
shutil.copyfile(affinity_source,root/'affinity.c')
subprocess.run(['cc','-shared','-fPIC','-O2','-Wall','-Wextra','-Werror',
                '-I'+str(jdk/'include'),'-I'+str(jdk/'include/linux'),
                str(affinity_source),'-o',str(root/'libbench-affinity.so')],check=True)
launcher=root/'lucene';launcher.write_text('''#!/bin/sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
exec "$ROOT/runtime/bin/java" -Xms256m -Xmx1536m --add-modules=jdk.incubator.vector --enable-native-access=ALL-UNNAMED -cp "$ROOT/classes:$ROOT/lucene-core-10.5.2.jar" LuceneBench "$@"
''');launcher.chmod(0o755)
java=str(root/'runtime/bin/java')
modules=subprocess.check_output([java,'--list-modules'],text=True)
if 'jdk.management@' not in modules: raise SystemExit('Private runtime lacks jdk.management; move it aside and rerun setup')
(root/'bundle.json').write_text(json.dumps({'lucene':VERSION,'lucene_sha512':SHA512,'java':subprocess.check_output([java,'-version'],stderr=subprocess.STDOUT,text=True),'runtime':'private jlink image from locally installed JDK; no external JAVA_HOME needed'},indent=2)+'\n')
(root/'README.txt').write_text('Portable Lucene 10.5.2 + private Java runtime. No installation needed.\n\n./lucene index /path/to/tokens.bin /path/to/NEW-index-directory\n./lucene bench /path/to/index ./queries.tsv 500 100\n\nThe index and token files can live outside this directory. Paths are command arguments.\nCopy this entire directory to relocate it on compatible Linux x86-64 systems.\nFull benchmark sources and instructions: benchmarks/lucene/ in the search-engine repository.\n')
print(f'Portable bundle ready: {launcher}')
