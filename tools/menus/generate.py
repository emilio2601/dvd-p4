#!/usr/bin/env python3
"""Author synthetic menu discs. External tools are black boxes."""
import argparse, json, math, os, shutil, subprocess
import xml.etree.ElementTree as ET
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont
parser=argparse.ArgumentParser()
parser.add_argument('output',type=Path)
parser.add_argument('--aspect',choices=['4:3','16:9'],default='16:9')
parser.add_argument('--captions',action='store_true')
parser.add_argument('--linear',action='store_true',help='Author the title without menus or VM commands for P4 session tests')
parser.add_argument('--silent',action='store_true',help='Remove title audio for silent route tests; requires --linear')
parser.add_argument('--video-seconds',type=float,default=6,help='Title video duration, at least six seconds; longer video requires --linear')
parser.add_argument('--audio-seconds',type=float,default=6,help='Title audio duration, above zero and no longer than video; shorter audio requires --linear')
args=parser.parse_args()
if args.silent and not args.linear:parser.error('--silent requires --linear')
if not math.isfinite(args.video_seconds) or args.video_seconds < 6:parser.error('--video-seconds must be at least six')
if args.video_seconds != 6 and not args.linear:parser.error('long video requires --linear')
if not math.isfinite(args.audio_seconds) or not 0 < args.audio_seconds <= args.video_seconds:parser.error('--audio-seconds must be above zero and no longer than video')
if args.audio_seconds != 6 and (not args.linear or args.silent):parser.error('short audio requires --linear without --silent')
root=args.output.resolve();root.mkdir(parents=True,exist_ok=False)
records=[]
def run(cmd,stdin=None,stdout=None):
    record={'command':list(map(str,cmd)),'stdin':str(stdin) if stdin else None,'stdout_file':str(stdout) if stdout else None}
    with open(stdin,'rb') if stdin else open(os.devnull,'rb') as inp:
        if stdout:
            with open(stdout,'wb') as out:r=subprocess.run(record['command'],stdin=inp,stdout=out,stderr=subprocess.PIPE,env={**os.environ,'VIDEO_FORMAT':'NTSC'})
        else:r=subprocess.run(record['command'],stdin=inp,capture_output=True,env={**os.environ,'VIDEO_FORMAT':'NTSC'})
    record.update(exit_code=r.returncode,stderr=r.stderr.decode(errors='replace'));records.append(record)
    if r.returncode:
        (root/'failed-manifest.json').write_text(json.dumps({'tools':versions,'commands':records},indent=2)+'\n')
        raise RuntimeError(record['stderr'])
versions={}
for name,flag in [('ffmpeg','-version'),('dvdauthor','--help'),('spumux','--help'),('mkisofs','--version')]:
    path=Path(shutil.which(name));r=subprocess.run([str(path),flag],capture_output=True)
    versions[name]={'binary':str(path),'version':(r.stdout+r.stderr).decode(errors='replace').splitlines()[:4]}
font=ImageFont.truetype('/System/Library/Fonts/Supplemental/Arial.ttf',26)
rects=[(30,150,340,210),(380,150,690,210),(30,290,340,350),(380,290,690,350)]
menus=[('root',['PLAY','CHAPTERS','AUDIO','RESUME']),('chapters',['CHAPTER 1','CHAPTER 2','BACK','BACK']),('audio',['ENGLISH','FRENCH','BACK','BACK'])]
for name,labels in menus:
    image=Image.new('RGB',(720,480),(20,30,45));draw=ImageDraw.Draw(image)
    for x in range(0,720,60):draw.line((x,0,x,479),fill=(45,60,75))
    for y in range(0,480,60):draw.line((0,y,719,y),fill=(45,60,75))
    draw.text((30,30),f'DVD MENU TEST / {args.aspect} / {name.upper()}',font=font,fill='white')
    # This ellipse becomes a circle after the declared display stretch.
    ratio=(16/9 if args.aspect=='16:9' else 4/3)/(720/480)
    draw.ellipse((360-35/ratio,85,360+35/ratio,155),outline='white',width=3)
    for box,label in zip(rects,labels):draw.rectangle(box,outline=(130,150,170),width=2);draw.text((box[0]+18,box[1]+15),label,font=font,fill='white')
    image.save(root/f'{name}.png')
    for kind,colour in [('normal',(0,0,0,0)),('highlight',(255,220,0,255)),('select',(0,255,80,255))]:
        overlay=Image.new('RGBA',(720,480));d=ImageDraw.Draw(overlay)
        for box in rects:d.rectangle(box,outline=colour,width=4)
        overlay.save(root/f'{name}-{kind}.png')
    base=root/f'{name}-base.mpg'
    source=['-loop','1','-i',root/f'{name}.png']
    if name=='chapters':
        frames=root/'motion';frames.mkdir()
        for frame in range(60):
            picture=image.copy();d=ImageDraw.Draw(picture)
            x=30+frame*10;d.ellipse((x,395,x+20,415),fill='yellow')
            picture.save(frames/f'{frame:03}.png')
        source=['-framerate','30000/1001','-i',frames/'%03d.png']
    run(['ffmpeg','-nostdin','-y','-v','error',*source,'-t','2','-r','30000/1001','-target','ntsc-dvd','-an','-aspect',args.aspect,'-g','15','-bf','0','-f','dvd',base])
    buttons=''.join(f'<button name="b{i+1}" x0="{x0}" y0="{y0}" x1="{x1}" y1="{y1}" up="b{((i-2)%4)+1}" down="b{((i+2)%4)+1}" left="b{((i-1)%4)+1}" right="b{((i+1)%4)+1}" />' for i,(x0,y0,x1,y1) in enumerate(rects))
    xml=root/f'{name}-spu.xml';xml.write_text(f'<subpictures><stream><spu start="00:00:00.00" force="yes" image="{root/f"{name}-normal.png"}" highlight="{root/f"{name}-highlight.png"}" select="{root/f"{name}-select.png"}">{buttons}</spu></stream></subpictures>')
    run(['spumux',xml],stdin=base,stdout=root/f'{name}.mpg')
program=root/'title.mpg'
run(['ffmpeg','-nostdin','-y','-v','error','-f','lavfi','-i',f'testsrc2=size=720x480:rate=30000/1001:duration={args.video_seconds:g}','-f','lavfi','-i',f'sine=frequency=440:sample_rate=48000:duration={args.audio_seconds:g}','-f','lavfi','-i',f'sine=frequency=660:sample_rate=48000:duration={args.audio_seconds:g}','-map','0:v','-map','1:a','-map','2:a','-target','ntsc-dvd','-aspect',args.aspect,'-g','15','-bf',('2' if args.captions else '0'),'-flags','+cgop','-sc_threshold','1000000000','-c:a','ac3','-ac','2','-b:a','192k','-f','dvd',program])
if args.captions:
    # Independent fixture writer: FCC 15.119 commands; McPoodle DVD GOP wrapper.
    elementary=root/'title.m2v'
    run(['ffmpeg','-nostdin','-y','-v','error','-i',program,'-map','0:v:0','-c:v','copy','-f','mpeg2video',elementary])
    fields=[{},{}]
    def phrase(field,frame,control,text):
        words=[(control,0x20),(control,0x20),(control,0x2e),(control,0x70)]
        data=text.encode('ascii')
        if len(data)%2:data+=b'\x00'
        words+=list(zip(data[::2],data[1::2]))+[(control,0x2f),(control,0x2f)]
        for n,word in enumerate(words):fields[field][frame+n]=word
    phrase(0,0,0x14,'CC1 Pop-on')
    phrase(1,0,0x14,'CC3 Field two')
    phrase(0,30,0x1c,'CC2 Alternate')
    phrase(1,30,0x1c,'CC4 Alternate')
    for frame,word in enumerate([(0x14,0x25),(0x14,0x70),(ord('R'),ord('U')),(0x14,0x2d),(ord('U'),ord('P'))],60):fields[0][frame]=word
    for frame,word in enumerate([(0x14,0x29),(0x11,0x40),(ord('P'),ord('A')),(ord('I'),ord('N')),(ord('T'),0)],100):fields[0][frame]=word
    fields[0][160]=(0x14,0x2c)
    data=elementary.read_bytes();starts=[];at=0
    while True:
        at=data.find(b'\x00\x00\x01\xb8',at)
        if at<0:break
        starts.append(at);at+=4
    built=bytearray();previous=0;frame=0
    for index,start in enumerate(starts):
        end=starts[index+1] if index+1<len(starts) else len(data)
        gop=data[start:end];refs=[];at=0
        while True:
            at=gop.find(b'\x00\x00\x01\x00',at)
            if at<0:break
            refs.append((gop[at+4]<<2)|(gop[at+5]>>6));at+=4
        count=max(refs)+1
        assert count<=15 and sorted(refs)==list(range(count))
        packet=bytearray([0,0,1,0xb2,0x43,0x43,1,0xf8,0x80|(count<<1)])
        for n in range(count):
            for field in range(2):
                pair=fields[field].get(frame+n,(0,0))
                packet.append(0xff-field)
                for byte in pair:packet.append(byte | (0x80 if byte.bit_count()%2==0 else 0))
        built+=data[previous:start+8]+packet;previous=start+8;frame+=count
    built+=data[previous:]
    captioned=root/'title-captioned.m2v';captioned.write_bytes(built)
    output=root/'title-captioned.mpg'
    run(['ffmpeg','-nostdin','-y','-v','error','-fflags','+genpts','-r','30000/1001','-i',captioned,'-i',program,'-map','0:v:0','-map','1:a','-c','copy','-f','dvd',output])
    program=output
if args.silent:
    output=root/'title-silent.mpg'
    run(['ffmpeg','-nostdin','-y','-v','error','-i',program,'-map','0:v:0','-c','copy','-an','-f','dvd',output])
    program=output
# Two independently authored subtitle streams, with a forced caption in each.
subtitle_tags=[]
for stream,language in enumerate(['en','fr']):
    entries=[]
    for caption,(start,end,forced) in enumerate([(0.5,2.0,False),(2.2,2.8,True),(3.2,5.5,False)]):
        bitmap=Image.new('RGBA',(720,480));d=ImageDraw.Draw(bitmap);d.fontmode='1'
        d.rectangle((100,400,620,450),fill=(0,0,0,255))
        d.text((120,410),f'{language.upper()} CAPTION {caption+1}'+(' FORCED' if forced else ''),font=font,fill=(255,255,255,255))
        picture=root/f'subtitle-{language}-{caption}.png';bitmap.save(picture)
        entries.append(f'<spu start="00:00:{start:05.2f}" end="00:00:{end:05.2f}" image="{picture}"'+(' force="yes"' if forced else '')+'/>')
    subtitle_xml=root/f'subtitle-{language}.xml'
    subtitle_xml.write_text('<subpictures><stream>'+''.join(entries)+'</stream></subpictures>')
    output=root/f'title-subtitle-{language}.mpg'
    run(['spumux','-s',str(stream),subtitle_xml],stdin=program,stdout=output)
    program=output
    mode='widescreen' if args.aspect=='16:9' else 'normal'
    subtitle_tags.append(f'<subpicture lang="{language}"><stream mode="{mode}" id="{stream}"/></subpicture>')
def pgc(name,entry,commands,still=True):
    buttons=''.join(f'<button name="b{i+1}">{c}</button>' for i,c in enumerate(commands))
    return f'<pgc entry="{entry}"'+(' pause="inf"' if still else '')+f'><pre>button=1024;</pre><vob file="{root/f"{name}.mpg"}"/>{buttons}<post>jump menu {2 if name=="chapters" else 1};</post></pgc>'
xml=root/'author.xml'
xml.write_text(f'''<dvdauthor dest="{root/'dvd'}"><vmgm><fpc>jump titleset 1 menu;</fpc></vmgm><titleset><menus lang="en"><video format="ntsc" aspect="{args.aspect}"/><subpicture><stream mode="{'widescreen' if args.aspect=='16:9' else 'normal'}" id="0"/></subpicture>
{pgc('root','root',['jump title 1;','jump menu 2;','jump menu 3;','resume;'])}
{pgc('chapters','ptt',['jump title 1 chapter 1;','jump title 1 chapter 2;','jump menu 1;','jump menu 1;'],False)}
{pgc('audio','audio',['audio=0; jump menu 1;','audio=1; jump menu 1;','jump menu 1;','jump menu 1;'])}
</menus><titles><video format="ntsc" aspect="{args.aspect}"/><audio format="ac3" channels="2" lang="en"/><audio format="ac3" channels="2" lang="fr"/>{"".join(subtitle_tags)}<pgc><pre>subtitle=64;</pre><vob file="{program}" chapters="0,3"/><post>call menu;</post></pgc></titles></titleset></dvdauthor>''')
if args.linear:
    tree=ET.parse(xml);disc=tree.getroot()
    disc.find('vmgm').clear()
    titleset=disc.find('titleset');titleset.remove(titleset.find('menus'))
    if args.silent:
        titles=titleset.find('titles')
        for audio in titles.findall('audio'):titles.remove(audio)
    title=titleset.find('titles/pgc')
    for kind in ['pre','post']:title.remove(title.find(kind))
    tree.write(xml,encoding='unicode')
run(['dvdauthor','-x',xml]);run(['mkisofs','-dvd-video','-udf','-o',root/'menus.iso',root/'dvd'])
(root/'manifest.json').write_text(json.dumps({'source':'Project-owned generated grid, circle, labelled buttons, test pattern and sine tones','aspect':args.aspect,'captions':args.captions,'linear':args.linear,'silent':args.silent,'audio_seconds':args.audio_seconds,'video_seconds':args.video_seconds,'generator':'tools/menus/generate.py','tools':versions,'commands':records},indent=2)+'\n')
print(root/'menus.iso')
