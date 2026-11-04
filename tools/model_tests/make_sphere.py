"""Сфера с текстурой-шахматкой PNG для examples/model: python3 tools/model_tests/make_sphere.py"""
import json, math, struct, zlib
def png(w,h,pixel):
    raw=b''.join(b'\x00'+b''.join(bytes(pixel(x,y)) for x in range(w)) for y in range(h))
    def chunk(k,d): return struct.pack('>I',len(d))+k+d+struct.pack('>I',zlib.crc32(k+d)&0xffffffff)
    return b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('>IIBBBBB',w,h,8,6,0,0,0))+chunk(b'IDAT',zlib.compress(raw))+chunk(b'IEND',b'')
rings, segs = 24, 48
pos=[];nor=[];uv=[];idx=[]
for r in range(rings+1):
    t=math.pi*r/rings
    for s in range(segs+1):
        p=2*math.pi*s/segs
        n=(math.sin(t)*math.cos(p), math.cos(t), math.sin(t)*math.sin(p))
        pos.append(n); nor.append(n); uv.append((s/segs, r/rings))
for r in range(rings):
    for s in range(segs):
        a=r*(segs+1)+s; b=a+segs+1
        idx += [a, a+1, b, a+1, b+1, b]
def tri_ok():
    # check winding outward: (b-a)x(c-a) dot a > 0 for first non-degenerate
    pass
image=png(64,64,lambda x,y:(230,120,40,255) if ((x//8)+(y//8))%2 else (240,240,230,255))
blob=bytearray(); views=[]
def view(d):
    while len(blob)%4: blob.append(0)
    views.append({"buffer":0,"byteOffset":len(blob),"byteLength":len(d)}); blob.extend(d); return len(views)-1
P=view(b''.join(struct.pack('<3f',*p) for p in pos))
N=view(b''.join(struct.pack('<3f',*p) for p in nor))
U=view(b''.join(struct.pack('<2f',*p) for p in uv))
I=view(b''.join(struct.pack('<I',i) for i in idx))
IM=view(image)
lo=[min(p[i] for p in pos) for i in range(3)]; hi=[max(p[i] for p in pos) for i in range(3)]
doc={"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],
 "meshes":[{"primitives":[{"attributes":{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2},"indices":3,"material":0}]}],
 "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}],
 "textures":[{"source":0}],"images":[{"bufferView":IM,"mimeType":"image/png"}],
 "accessors":[{"bufferView":P,"componentType":5126,"type":"VEC3","count":len(pos),"min":lo,"max":hi},
  {"bufferView":N,"componentType":5126,"type":"VEC3","count":len(nor)},
  {"bufferView":U,"componentType":5126,"type":"VEC2","count":len(uv)},
  {"bufferView":I,"componentType":5125,"type":"SCALAR","count":len(idx)}],
 "bufferViews":views,"buffers":[{"byteLength":0}]}
while len(blob)%4: blob.append(0)
doc["buffers"][0]["byteLength"]=len(blob)
j=json.dumps(doc,separators=(',',':')).encode()
while len(j)%4: j+=b' '
glb=struct.pack('<III',0x46546C67,2,12+8+len(j)+8+len(blob))+struct.pack('<II',len(j),0x4E4F534A)+j+struct.pack('<II',len(blob),0x004E4942)+bytes(blob)
import os; open(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..', 'examples', 'model', 'sphere.glb'),'wb').write(glb); print(len(glb))
