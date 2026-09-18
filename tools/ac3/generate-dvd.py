#!/usr/bin/env python3
"""Make a project-owned DVD fixture using authoring binaries as black boxes."""
import hashlib
import json
from pathlib import Path
import subprocess

root = Path('work/ac3-dvd').resolve()
if root.exists():
    raise SystemExit(f'Output directory already exists: {root}')
root.mkdir(parents=True)
commands = []
def run(args):
    result = subprocess.run(args, capture_output=True, text=True)
    commands.append(dict(command=args, exit_code=result.returncode, stdout=result.stdout, stderr=result.stderr))
    if result.returncode: raise RuntimeError(result.stderr)
    return result

def digest(path): return hashlib.sha256(path.read_bytes()).hexdigest()

versions = {}
for name, flag in [('ffmpeg','-version'),('dvdauthor','--version'),('mkisofs','--version')]:
    result = subprocess.run([name,flag],capture_output=True,text=True)
    versions[name] = (result.stdout+result.stderr).strip()

# Two distinguishable tracks: stereo and 5.1, with independent synthetic tones.
program = root/'program.mpg'
run(['ffmpeg','-nostdin','-y','-v','error',
     '-f','lavfi','-i','testsrc2=size=352x240:rate=30000/1001:duration=2',
     '-f','lavfi','-i','aevalsrc=0.1*sin(2*PI*440*t)|0.1*sin(2*PI*660*t):s=48000:d=2:c=stereo',
     '-f','lavfi','-i','aevalsrc=0.06*sin(2*PI*220*t)|0.06*sin(2*PI*330*t)|0.08*sin(2*PI*550*t)|0.02*sin(2*PI*60*t)|0.04*sin(2*PI*880*t)|0.04*sin(2*PI*1100*t):s=48000:d=2:c=5.1',
     '-map','0:v','-map','1:a','-map','2:a','-target','ntsc-dvd','-s','352x240','-aspect','4:3',
     '-g','15','-bf','0','-flags','+cgop','-sc_threshold','1000000000','-b:v','1000k',
     '-c:a','ac3','-b:a:0','192k','-b:a:1','448k','-ar','48000','-f','dvd',str(program)])
xml=root/'author.xml'
xml.write_text(f'''<dvdauthor dest="{root/'dvd'}"><vmgm /><titleset><titles>
<video format="ntsc" aspect="4:3" />
<audio format="ac3" channels="2" lang="en" /><audio format="ac3" channels="6" lang="fr" />
<pgc><vob file="{program}" chapters="0,1" /><post>exit;</post></pgc>
</titles></titleset></dvdauthor>\n''')
run(['env','VIDEO_FORMAT=NTSC','dvdauthor','-x',str(xml)])
image=root/'ac3.iso'
run(['mkisofs','-dvd-video','-udf','-o',str(image),str(root/'dvd')])
files={str(path.relative_to(root)):digest(path) for path in root.rglob('*') if path.is_file() and path.name!='manifest.json'}
(root/'manifest.json').write_text(json.dumps(dict(source='project-owned lavfi synthetic video and tones; exact source filters are in commands',versions=versions,commands=commands,sha256=files),indent=2)+'\n')
print(image)
