#!/usr/bin/env python3
"""Independent synthetic AC-3 writer for long/short transform tests.

ETSI TS 102 366 V1.4.1, 4.3, 6.1, 6.2, 6.3 and 6.10.1.
No production code or tables are used. Constant zero exponents, maximum SNR
and fast gain, and minimum floor force all 73 mantissas to signed 16 bits.
"""
import hashlib
import json
from pathlib import Path
import subprocess

class Writer:
    def __init__(self): self.bits = []
    def put(self, value, width):
        assert 0 <= value < 1 << width
        self.bits += [(value >> bit) & 1 for bit in reversed(range(width))]
    def finish(self, size):
        assert len(self.bits) < size*8-17
        self.bits += [0]*(size*8-len(self.bits))
        return bytearray(sum(self.bits[i+j] << (7-j) for j in range(8)) for i in range(0,len(self.bits),8))

def polynomial_remainder(data):
    # Polynomial long division, with no table or production CRC helper.
    value = 0
    for byte in data:
        for bit in range(7,-1,-1):
            value = (value << 1) | ((byte >> bit) & 1)
            if value & 0x10000: value ^= 0x18005
    for _ in range(16):
        value <<= 1
        if value & 0x10000: value ^= 0x18005
    return value

def fix_crc(data):
    split = ((len(data)//2)//2 + (len(data)//2)//8)*2
    goal = polynomial_remainder(data[2:split])
    basis = {}
    for bit in range(16):
        trial = bytearray(data[2:split]); trial[bit//8] ^= 1 << (7-bit%8)
        value = polynomial_remainder(trial)^goal
        mask = 1 << (15-bit)
        while value:
            lead = value.bit_length()-1
            if lead not in basis:
                basis[lead] = (value,mask); break
            v,m = basis[lead]; value ^= v; mask ^= m
    answer = 0
    while goal:
        v,m = basis[goal.bit_length()-1]; goal ^= v; answer ^= m
    data[2:4] = answer.to_bytes(2,'big')
    data[-2:] = polynomial_remainder(data[split:-2]).to_bytes(2,'big')
    assert polynomial_remainder(data[2:split]) == 0
    assert polynomial_remainder(data[split:]) == 0
    return bytes(data)

def frame(number):
    w = Writer()
    for value,width in [(0x0b77,16),(0,16),(0,2),(28,6),(8,5),(0,3),(1,3),(0,1),(31,5)]: w.put(value,width)
    # compression, language, production, copyright, original, two timecodes,
    # extra BSI: all absent/zero.
    w.put(0,8)
    for block in range(6):
        short = [0,1,1,0,1,0][block]
        w.put(short,1);w.put(0,1);w.put(0,1) # block switch, dither, dynrng
        w.put(int(block==0),1)
        if block==0: w.put(0,1) # coupling off
        w.put(1 if block==0 else 0,2)
        if block==0:
            w.put(0,6);w.put(0,4) # 73 bins, absolute exponent zero
            for _ in range(24): w.put(62,7) # three zero deltas
            w.put(0,2) # gain range
        w.put(int(block==0),1)
        if block==0:
            w.put(0,2);w.put(0,2);w.put(0,2);w.put(0,2);w.put(7,3)
        w.put(int(block==0),1)
        if block==0: w.put(63,6);w.put(15,4);w.put(7,3)
        w.put(0,1);w.put(0,1) # no delta allocation or skipped bits
        for bin in range(73):
            # Distinct coefficients exercise both even/odd short transforms.
            value = (40 + 7*block + 11*number) * (-1 if bin%2 else 1) if bin in [0,1,6,13,20,39,72] else 0
            w.put(value & 65535,16)
    return fix_crc(w.finish(1536))

def coupled_frame():
    w = Writer()
    # Stereo, 640 kbit/s, three coupling sub-bands in two coupling bands.
    for value,width in [(0x0b77,16),(0,16),(0,2),(36,6),(8,5),(0,3),(2,3),(0,2),(0,1),(31,5)]: w.put(value,width)
    w.put(0,8)
    for block in range(6):
        w.put(0,2);w.put(0,2);w.put(0,1) # long transforms, no dither/dynrng
        w.put(int(block==0),1)
        if block==0:
            w.put(1,1);w.put(3,2);w.put(1,1) # coupling, both channels, phase
            w.put(0,4);w.put(0,4);w.put(1,1);w.put(0,1)
        for channel in range(2):
            w.put(int(block==0),1)
            if block==0:
                w.put(0,2)
                for exponent,mantissa in ([(2,0),(3,8)] if channel==0 else [(2,8),(3,0)]):
                    w.put(exponent,4);w.put(mantissa,4)
        if block==0: w.put(1,1);w.put(0,1) # opposite phase in first band
        w.put(int(block==0),1)
        if block==0: w.put(3,2) # rematrix both bands below coupling
        for _ in range(3): w.put(1 if block==0 else 0,2)
        if block==0:
            w.put(0,4)
            for _ in range(12):w.put(62,7)
            for _channel in range(2):
                w.put(0,4)
                for _ in range(12):w.put(62,7)
                w.put(0,2)
        w.put(int(block==0),1)
        if block==0:
            w.put(0,2);w.put(0,2);w.put(0,2);w.put(0,2);w.put(7,3)
        w.put(int(block==0),1)
        if block==0:
            w.put(63,6)
            for _ in range(3):w.put(15,4);w.put(7,3)
        w.put(int(block==0),1)
        if block==0:w.put(0,3);w.put(0,3)
        w.put(0,1);w.put(0,1)
        # First channel, coupling, then second channel; all bap=15.
        for section,count in enumerate([37,36,37]):
            for bin in range(count):
                value=(29+block*11+section*17)*(-1 if bin%3==0 else 1) if bin%7==0 else 0
                w.put(value & 65535,16)
    return fix_crc(w.finish(2560))

def main():
    output = Path('testdata/ac3');output.mkdir(parents=True,exist_ok=True)
    stream = frame(0)+frame(1)
    path = output/'switching.ac3';path.write_bytes(stream)
    ref = output/'switching.f32'
    command = ['ffmpeg','-nostdin','-y','-v','error','-drc_scale','0','-i',str(path),'-f','f32le','-c:a','pcm_f32le',str(ref)]
    result=subprocess.run(command,check=True,capture_output=True)
    assert not result.stderr, result.stderr
    manifest = dict(source='manual synthetic bitstream', generator='tools/ac3/manual-fixture.py',
        specification='ETSI TS 102 366 V1.4.1 (2017-09), 4.3, 6.1, 6.2, 6.3, 6.9.4, 6.10.1',
        input_sha256=hashlib.sha256(stream).hexdigest(), reference_sha256=hashlib.sha256(ref.read_bytes()).hexdigest(),
        oracle=subprocess.check_output(['ffmpeg','-version']).decode().splitlines()[0],command=command,outcome='exit 0; no decoder diagnostics',
        samples_per_channel=3072,channels=1,sample_rate=48000)
    (output/'switching-manifest.json').write_text(json.dumps(manifest,indent=2)+'\n')
    stream = coupled_frame()
    path = output/'coupled.ac3';path.write_bytes(stream)
    ref = output/'coupled.f32'
    command = ['ffmpeg','-nostdin','-y','-v','error','-drc_scale','0','-i',str(path),'-f','f32le','-c:a','pcm_f32le',str(ref)]
    result = subprocess.run(command,check=True,capture_output=True)
    assert not result.stderr, result.stderr
    manifest.update(input_sha256=hashlib.sha256(stream).hexdigest(),reference_sha256=hashlib.sha256(ref.read_bytes()).hexdigest(),command=command,samples_per_channel=1536,channels=2)
    (output/'coupled-manifest.json').write_text(json.dumps(manifest,indent=2)+'\n')

if __name__=='__main__':main()
