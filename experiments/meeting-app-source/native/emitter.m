// Harmless, local output only. No input AudioQueue, filesystem, network or user settings.
#import <Foundation/Foundation.h>
#import <AudioToolbox/AudioToolbox.h>
#include <stdatomic.h>
#include <math.h>
#include <stdio.h>

enum { RATE=48000, FRAMES=480, BUFFERS=3 };
typedef struct { atomic_bool active; atomic_uint_fast64_t produced, first_tone, second_tone; atomic_bool failed; uint64_t frame; unsigned fixture; } Emitter;

static void output(void *opaque, AudioQueueRef queue, AudioQueueBufferRef buffer) {
    Emitter *e=opaque;
    float *out=buffer->mAudioData;
    static const double tones[2][2]={{600,850},{1450,1850}};
    bool active=atomic_load_explicit(&e->active,memory_order_acquire);
    uint64_t counts[2]={0};
    for (unsigned i=0;i<FRAMES;++i) {
        uint64_t n=e->frame++ % RATE;
        int tone=n<RATE/5 ? 0 : (n>=3*RATE/10 && n<RATE/2 ? 1 : -1);
        double v=0;
        if(active && tone>=0) {
            uint64_t off=tone==0 ? n : n-3*RATE/10;
            uint64_t edge=off < RATE/5-1-off ? off : RATE/5-1-off;
            double ramp=fmin(1.0,(double)edge/(RATE/100)); // gentle edges
            v=0.055*ramp*sin(2*M_PI*tones[e->fixture-1][tone]*(double)n/RATE);
            counts[tone]++;
        }
        out[i]=(float)v;
    }
    buffer->mAudioDataByteSize=FRAMES*sizeof(float);
    if (AudioQueueEnqueueBuffer(queue,buffer,0,NULL)!=noErr) {
        atomic_store(&e->failed,true);
    } else {
        atomic_fetch_add(&e->first_tone,counts[0]);
        atomic_fetch_add(&e->second_tone,counts[1]);
        atomic_fetch_add(&e->produced,FRAMES);
    }
}

int main(int argc,const char *argv[]) {
    (void)argv;
    @autoreleasepool {
        if(argc!=1) return 2;
        NSString *bundle=NSBundle.mainBundle.bundleIdentifier;
        unsigned fixture=[bundle isEqualToString:@"io.github.naoya5.murmur.experiment.source-a"] ? 1 :
            [bundle isEqualToString:@"io.github.naoya5.murmur.experiment.source-b"] ? 2 : 0;
        if(!fixture) return 2;
        Emitter *e=calloc(1,sizeof(*e));
        if(!e) return 2;
        e->fixture=fixture;
        atomic_init(&e->active,false); atomic_init(&e->produced,0); atomic_init(&e->first_tone,0); atomic_init(&e->second_tone,0); atomic_init(&e->failed,false);
        AudioStreamBasicDescription fmt={.mSampleRate=RATE,.mFormatID=kAudioFormatLinearPCM,
            .mFormatFlags=kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | kAudioFormatFlagsNativeEndian,
            .mBytesPerPacket=sizeof(float),.mFramesPerPacket=1,.mBytesPerFrame=sizeof(float),
            .mChannelsPerFrame=1,.mBitsPerChannel=32};
        AudioQueueRef queue=NULL;
        if(AudioQueueNewOutput(&fmt,output,e,NULL,NULL,0,&queue)!=noErr || !queue) return 3;
        for(unsigned i=0;i<BUFFERS;++i) {
            AudioQueueBufferRef buffer=NULL;
            if(AudioQueueAllocateBuffer(queue,FRAMES*sizeof(float),&buffer)!=noErr || !buffer) return 3;
            output(e,queue,buffer);
        }
        if(atomic_load(&e->failed) || AudioQueueStart(queue,NULL)!=noErr) return 3;
        puts("READY"); fflush(stdout);
        char line[16];
        int rc=0;
        while(fgets(line,sizeof(line),stdin)) {
            if(!strcmp(line,"ON\n")) atomic_store(&e->active,true);
            else if(!strcmp(line,"OFF\n")) atomic_store(&e->active,false);
            else if(strcmp(line,"STATUS\n")) { rc=4; break; }
            if(atomic_load(&e->failed) || printf("OK %llu %llu %llu\n",(unsigned long long)atomic_load(&e->produced), (unsigned long long)atomic_load(&e->first_tone), (unsigned long long)atomic_load(&e->second_tone))<0 || fflush(stdout)) { rc=4; break; }
        }
        atomic_store(&e->active,false);
        OSStatus stopped=AudioQueueStop(queue,true);
        OSStatus disposed=AudioQueueDispose(queue,true);
        if(stopped==noErr && disposed==noErr) free(e);
        else rc=5; // never free callback state on uncertain closure
        return rc;
    }
}
