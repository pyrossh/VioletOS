"""Host-only screenshot transport tests. No USB. (What the phone answers: system/supervisor/tests/boards/fogona.rs.)"""
from pathlib import Path
import os,subprocess,tempfile,unittest

HERE=Path(__file__).resolve().parent
ROOT=HERE.parents[1]

def block(text,marker):
 start=text.index(marker);opening=text.index('{',start);depth=1;end=opening+1
 while depth:
  depth+=(text[end]=='{')-(text[end]=='}');end+=1
 return text[start:end]

class ScreenshotTests(unittest.TestCase):
 def test_real_host_transport_never_accepts_old_half_frame(self):
  with tempfile.TemporaryDirectory() as tmp:
   d=Path(tmp)
   helper=block((HERE/'fogona_host.c').read_text(),'static int screenshot(')
   c=r'''
#include <stdint.h>
#include <stdio.h>
#include <stddef.h>
typedef struct libusb_device_handle libusb_device_handle;
enum{LIBUSB_ERROR_IO=-1,LIBUSB_ERROR_PIPE=-9};
#define LIBUSB_CALL
int fake_control_transfer(libusb_device_handle*,uint8_t,uint8_t,uint16_t,uint16_t,unsigned char*,uint16_t,unsigned);
#define libusb_control_transfer fake_control_transfer
HOST_HELPER
#include <assert.h>
static unsigned calls,mode;static int full;
int LIBUSB_CALL fake_control_transfer(libusb_device_handle*h,uint8_t type,uint8_t req,uint16_t y,uint16_t index,unsigned char*data,uint16_t len,unsigned timeout){
 (void)h;(void)timeout;assert(type==0xc0&&req==0x55);assert(index==(unsigned)full);assert(len==(full?2160:1080));assert(y==calls*(full?1:2));calls++;
 if(mode==1)return 1080;if(mode==2)return LIBUSB_ERROR_PIPE;
 for(unsigned x=0;x<len/3;x++){unsigned col=x*(full?1:2);data[x*3]=col;data[x*3+1]=y;data[x*3+2]=col^y;}return len;
}
int main(int argc,char**argv){
 assert(argc==2);char path[1024];
 full=1;snprintf(path,sizeof path,"%s/full.ppm",argv[1]);assert(screenshot(NULL,path,full)==0&&calls==1600);
 full=0;calls=0;snprintf(path,sizeof path,"%s/half.ppm",argv[1]);assert(screenshot(NULL,path,full)==0&&calls==800);
 full=1;calls=0;mode=1;snprintf(path,sizeof path,"%s/old.ppm",argv[1]);assert(screenshot(NULL,path,full)==LIBUSB_ERROR_IO&&calls==1);
 calls=0;mode=2;snprintf(path,sizeof path,"%s/private.ppm",argv[1]);assert(screenshot(NULL,path,full)==LIBUSB_ERROR_PIPE&&calls==1);
}
'''.replace('HOST_HELPER',helper)
   (d/'host.c').write_text(c)
   subprocess.run([os.environ.get('CC') or 'cc','-O2',str(d/'host.c'),'-o',str(d/'host')],check=True)
   subprocess.run([str(d/'host'),str(d)],check=True)
   for name,w,h,step in [('full',720,1600,1),('half',360,800,2)]:
    magic,dim,maxv,rgb=(d/(name+'.ppm')).read_bytes().split(b'\n',3)
    self.assertEqual((magic,dim,maxv),(b'P6',f'{w} {h}'.encode(),b'255'));self.assertEqual(len(rgb),w*h*3)
    for x,y in [(0,0),(1,1),(w-1,h-1)]:
     xx,yy=x*step,y*step;off=(y*w+x)*3
     self.assertEqual(rgb[off:off+3],bytes((xx&255,yy&255,(xx^yy)&255)))
   self.assertFalse((d/'old.ppm').exists());self.assertFalse((d/'private.ppm').exists())

if __name__=='__main__':unittest.main()
