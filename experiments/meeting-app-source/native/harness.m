// Isolated, manually consented experiment. Only its two own child fixture bundles are eligible.
#import <Foundation/Foundation.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreAudio/CATapDescription.h>
#import <CoreAudio/AudioHardwareTapping.h>


#import <Security/Security.h>
#include <dispatch/dispatch.h>
#include <libproc.h>
#include <mach/mach_time.h>
#include <sys/proc_info.h>
#include <sys/wait.h>
#include <sys/types.h>
#include <spawn.h>
#include <poll.h>
#include <fcntl.h>
#include <signal.h>
#include <stdatomic.h>
#include <time.h>
#include <math.h>
#include <unistd.h>
#include <errno.h>
#include "pure.h"

extern char **environ;
static NSString *bundle_id(unsigned fixture) {
    return fixture==1 ? @"io.github.naoya5.murmur.experiment.source-a" : @"io.github.naoya5.murmur.experiment.source-b";
}
typedef struct { pid_t pid; int commands, reports; unsigned fixture; bool joined, success; } Child;
static const Child EMPTY_CHILD={.pid=0,.commands=-1,.reports=-1};
static volatile sig_atomic_t stopping=0;
static void on_interrupt(int sig) { (void)sig; stopping=1; }
static double now(void) { struct timespec t={0}; clock_gettime(CLOCK_MONOTONIC,&t); return t.tv_sec + t.tv_nsec*1e-9; }
static void wait_ms(unsigned ms) { struct timespec t={ms/1000,(long)(ms%1000)*1000000}; nanosleep(&t,NULL); }
static void close_fd(int *fd) { if(*fd>=0) close(*fd); *fd=-1; }

static bool child_alive(Child *child) {
    if(child->pid<=0 || child->joined) return false;
    int status=0;
    pid_t p=waitpid(child->pid,&status,WNOHANG);
    if(p==child->pid) { child->joined=true; child->success=WIFEXITED(status)&&WEXITSTATUS(status)==0; return false; }
    return p==0;
}
static bool stop_child(Child *child) {
    close_fd(&child->commands); close_fd(&child->reports);
    double end=now()+2;
    while(child_alive(child)&&now()<end) wait_ms(10);
    if(child_alive(child)) {
        // Only our own unreaped posix_spawn child; it cannot be a reused PID while alive.
        kill(child->pid,SIGTERM);
        end=now()+1;
        while(child_alive(child)&&now()<end) wait_ms(10);
    }
    if(child_alive(child)) {
        kill(child->pid,SIGKILL);
        end=now()+1;
        while(child_alive(child)&&now()<end) wait_ms(10);
    }
    return child->joined && child->success;
}
static bool line(Child *child,char *out,size_t size) {
    double end=now()+4;
    size_t n=0;
    while(n+1<size && now()<end) {
        struct pollfd fd={child->reports,POLLIN,0};
        if(poll(&fd,1,100)<0) { if(errno==EINTR) continue; return false; }
        if(!(fd.revents&POLLIN)) { if(fd.revents&(POLLERR|POLLHUP|POLLNVAL)) return false; continue; }
        ssize_t r=read(child->reports,&out[n],1);
        if(r!=1) return false;
        if(out[n++]=='\n') { out[n]=0; return true; }
    }
    return false;
}
static bool command(Child *child,const char *cmd,OutputDelta *stats) {
    if(!child_alive(child)) return false;
    size_t n=strlen(cmd);
    if(write(child->commands,cmd,n)!=(ssize_t)n) return false;
    char report[128];
    unsigned long long count=0,first=0,second=0;
    if(!line(child,report,sizeof(report))||sscanf(report,"OK %llu %llu %llu",&count,&first,&second)!=3) return false;
    if(stats) *stats=(OutputDelta){count,first,second};
    return true;
}
static bool output_delta(OutputDelta start,OutputDelta end,OutputDelta *result) {
    if(end.frames<start.frames||end.first_tone_frames<start.first_tone_frames||end.second_tone_frames<start.second_tone_frames) return false;
    *result=(OutputDelta){end.frames-start.frames,end.first_tone_frames-start.first_tone_frames,end.second_tone_frames-start.second_tone_frames};
    return true;
}
static NSURL *fixture_url(unsigned fixture) {
    NSURL *dir=[NSBundle.mainBundle.bundleURL URLByDeletingLastPathComponent];
    return [dir URLByAppendingPathComponent:fixture==1?@"EmitterA.app":@"EmitterB.app" isDirectory:YES];
}
static NSString *fixture_executable(unsigned fixture) {
    NSBundle *b=[NSBundle bundleWithURL:fixture_url(fixture)];
    if(![b.bundleIdentifier isEqualToString:bundle_id(fixture)]) return nil;
    return b.executableURL.URLByResolvingSymlinksInPath.path;
}
static bool fixture_signed(unsigned fixture) {
    SecStaticCodeRef code=NULL;
    OSStatus rc=SecStaticCodeCreateWithPath((__bridge CFURLRef)fixture_url(fixture),kSecCSDefaultFlags,&code);
    if(rc!=errSecSuccess || !code) return false;
    rc=SecStaticCodeCheckValidity(code,kSecCSStrictValidate,NULL);
    CFRelease(code);
    return rc==errSecSuccess;
}
static bool make_pipe(int fds[2]) {
    if(pipe(fds)) return false;
    if(fcntl(fds[0],F_SETFD,FD_CLOEXEC)||fcntl(fds[1],F_SETFD,FD_CLOEXEC)) {
        close(fds[0]);close(fds[1]);return false;
    }
    return true;
}
static bool launch(unsigned fixture,Child *out) {
    *out=EMPTY_CHILD;
    if(!fixture_signed(fixture)) return false;
    NSString *path=fixture_executable(fixture);
    if(!path) return false;
    int in[2],reports[2];
    if(!make_pipe(in)) return false;
    if(!make_pipe(reports)) {close(in[0]);close(in[1]);return false;}
    posix_spawn_file_actions_t actions;
    int rc=posix_spawn_file_actions_init(&actions);
    bool initialized=rc==0;
    if(!rc) rc=posix_spawn_file_actions_adddup2(&actions,in[0],STDIN_FILENO);
    if(!rc) rc=posix_spawn_file_actions_adddup2(&actions,reports[1],STDOUT_FILENO);
    if(!rc) rc=posix_spawn_file_actions_addclose(&actions,in[1]);
    if(!rc) rc=posix_spawn_file_actions_addclose(&actions,reports[0]);
    char *args[]={(char *)path.fileSystemRepresentation,NULL};
    pid_t pid=0;
    if(!rc) rc=posix_spawn(&pid,args[0],&actions,NULL,args,environ);
    if(initialized) posix_spawn_file_actions_destroy(&actions);
    close(in[0]);close(reports[1]);
    if(rc || pid<=0) {close(in[1]);close(reports[0]);return false;}
    *out=(Child){.pid=pid,.fixture=fixture,.commands=in[1],.reports=reports[0]};
    char ready[16];
    if(!line(out,ready,sizeof(ready))||strcmp(ready,"READY\n")) {stop_child(out);return false;}
    return true;
}
static bool exact_instance(Child *child,Instance *instance) {
    if(!child_alive(child)) return false;
    struct proc_bsdinfo info={0};
    char path[PROC_PIDPATHINFO_MAXSIZE]={0};
    if(proc_pidinfo(child->pid,PROC_PIDTBSDINFO,0,&info,sizeof(info))!=(int)sizeof(info)
        || proc_pidpath(child->pid,path,sizeof(path))<=0 || !info.pbi_start_tvsec) return false;
    NSString *actual=[NSString stringWithUTF8String:path];
    NSString *expected=fixture_executable(child->fixture);
    if(!expected||![actual.stringByResolvingSymlinksInPath isEqualToString:expected]) return false;
    *instance=(Instance){.pid=child->pid,.started_seconds=info.pbi_start_tvsec,
        .started_micros=info.pbi_start_tvusec,.fixture=child->fixture};
    return true;
}
static AudioObjectPropertyAddress address(AudioObjectPropertySelector selector,AudioObjectPropertyScope scope) {
    return (AudioObjectPropertyAddress){selector,scope,kAudioObjectPropertyElementMain};
}
static bool read_property(AudioObjectID object,AudioObjectPropertySelector selector,AudioObjectPropertyScope scope,
                          void *value,UInt32 size,void const *qualifier,UInt32 qsize) {
    AudioObjectPropertyAddress prop=address(selector,scope); UInt32 actual=size;
    return AudioObjectGetPropertyData(object,&prop,qsize,qualifier,&actual,value)==noErr && actual==size;
}
#define GLOBAL kAudioObjectPropertyScopeGlobal
static Resolution resolve(Child *child) {
    Resolution res={0};
    if(!exact_instance(child,&res.instance)) return res;
    res.path_matches=1;
    pid_t pid=child->pid;
    if(!read_property(kAudioObjectSystemObject,kAudioHardwarePropertyTranslatePIDToProcessObject,GLOBAL,&res.object,sizeof(res.object),&pid,sizeof(pid))
       || res.object==kAudioObjectUnknown) {res.object=0;return res;}
    if(!read_property(res.object,kAudioProcessPropertyPID,GLOBAL,&res.reverse_pid,sizeof(res.reverse_pid),NULL,0)) {res.object=0;return res;}
    CFStringRef bundle=NULL;
    if(read_property(res.object,kAudioProcessPropertyBundleID,GLOBAL,&bundle,sizeof(bundle),NULL,0)&&bundle) {
        if([(__bridge NSString *)bundle isEqualToString:bundle_id(child->fixture)]) res.reverse_fixture=child->fixture;
    }
    if(bundle) CFRelease(bundle);
    return res;
}
static bool readback(AudioObjectID tap,AudioObjectID selected) {
    // The property is a CATapDescription object. Keep a strong local reference while reading it.
    __unsafe_unretained CATapDescription *returned=nil;
    if(!read_property(tap,kAudioTapPropertyDescription,GLOBAL,&returned,sizeof(returned),NULL,0)||!returned) return false;
    CATapDescription *desc=returned;
    return desc.processes.count==1 && desc.processes[0].unsignedIntValue==selected
        && !desc.isExclusive && desc.isPrivate && desc.isMixdown && !desc.isMono
        && desc.muteBehavior==CATapUnmuted && !desc.isProcessRestoreEnabled
        && desc.bundleIDs.count==0 && desc.deviceUID==nil;
}
typedef struct {
    atomic_bool fenced, collecting, exited, malformed;
    Detector *detector;
    unsigned channels,rate;
    double host_seconds_per_tick,last_host_start,last_host_end,max_gap_seconds,total_gap_seconds,total_overlap_seconds;
    bool has_host;
    AudioObjectID tap, aggregate;
    AudioDeviceIOProcID proc;
    bool attempted_proc, attempted_start, uncertain_tap, uncertain_aggregate;
    bool close_all, callback_safe;
    Metrics metrics;
} Capture;
static OSStatus capture(AudioObjectID device,const AudioTimeStamp *nowp,const AudioBufferList *input,
    const AudioTimeStamp *it,AudioBufferList *output,const AudioTimeStamp *ot,void *opaque) {
    (void)device;(void)nowp;(void)it;(void)output;(void)ot;
    Capture *c=opaque;
    if(atomic_load_explicit(&c->fenced,memory_order_acquire)||!atomic_load_explicit(&c->collecting,memory_order_acquire)) return noErr;
    if(!input || input->mNumberBuffers!=1 || !input->mBuffers[0].mData ||
       input->mBuffers[0].mNumberChannels!=c->channels ||
       input->mBuffers[0].mDataByteSize%(sizeof(float)*c->channels) ||
       ((uintptr_t)input->mBuffers[0].mData)%_Alignof(float)) {
        atomic_store(&c->malformed,true);atomic_store(&c->fenced,true);return noErr;
    }
    size_t samples=input->mBuffers[0].mDataByteSize/sizeof(float);
    if(!it || !(it->mFlags&kAudioTimeStampHostTimeValid) || !it->mHostTime || samples==0) {
        atomic_store(&c->malformed,true);atomic_store(&c->fenced,true);return noErr;
    }
    double host=(double)it->mHostTime*c->host_seconds_per_tick;
    if(c->has_host) {
        if(host<=c->last_host_start) {atomic_store(&c->malformed,true);atomic_store(&c->fenced,true);return noErr;}
        double delta=host-c->last_host_end, gap=fabs(delta);
        if(delta>0) c->total_gap_seconds+=delta;
        else c->total_overlap_seconds-=delta;
        if(gap>c->max_gap_seconds) c->max_gap_seconds=gap;
        if(gap>0.04) {atomic_store(&c->malformed,true);atomic_store(&c->fenced,true);return noErr;}
    }
    c->has_host=true;c->last_host_start=host;
    c->last_host_end=host+(double)(samples/c->channels)/c->rate;
    if(!atomic_load_explicit(&c->fenced,memory_order_acquire))
        detector_push(c->detector,input->mBuffers[0].mData,samples);
    return noErr;
}
static bool valid_format(AudioStreamBasicDescription f) {
    return f.mFormatID==kAudioFormatLinearPCM && isfinite(f.mSampleRate)&&f.mSampleRate>=8000&&f.mSampleRate<=384000
        && (f.mChannelsPerFrame==1||f.mChannelsPerFrame==2) && (f.mFormatFlags&kAudioFormatFlagIsFloat)
        && !(f.mFormatFlags&kAudioFormatFlagIsNonInterleaved) && !(f.mFormatFlags&kAudioFormatFlagIsBigEndian)
        && f.mBitsPerChannel==32 && f.mFramesPerPacket==1 && f.mBytesPerFrame==4*f.mChannelsPerFrame;
}
static bool open_hardware(Capture *c,AudioObjectID selected) {
    if(!selected || atomic_load(&c->fenced)) return false;
    CATapDescription *desc=[[CATapDescription alloc] initStereoMixdownOfProcesses:@[@(selected)]];
    desc.name=@"Murmur synthetic experiment"; desc.UUID=[NSUUID UUID];
    desc.privateTap=YES; desc.exclusive=NO; desc.muteBehavior=CATapUnmuted;
    desc.processRestoreEnabled=NO; // macOS 26+ only; never follow bundle identity to a restart
    desc.bundleIDs=@[]; // no persistent or auto-resolved bundle matching
    if(desc.processes.count!=1||desc.processes[0].unsignedIntValue!=selected||desc.isExclusive) return false;
    OSStatus rc=AudioHardwareCreateProcessTap(desc,&c->tap);
    if(rc!=noErr || !c->tap) { c->uncertain_tap=!c->tap;return false; }
    if(!readback(c->tap,selected)||atomic_load(&c->fenced)) return false;
    CFStringRef uid=NULL;
    if(!read_property(c->tap,kAudioTapPropertyUID,GLOBAL,&uid,sizeof(uid),NULL,0)||!uid) {
        if(uid) CFRelease(uid);return false;
    }
    NSString *tapUID=CFBridgingRelease(uid);
    NSDictionary *properties=@{
        @kAudioAggregateDeviceNameKey:@"Murmur synthetic experiment",
        @kAudioAggregateDeviceUIDKey:[@"io.github.naoya5.murmur.experiment." stringByAppendingString:[NSUUID UUID].UUIDString],
        @kAudioAggregateDeviceIsPrivateKey:@YES,@kAudioAggregateDeviceIsStackedKey:@NO,
        @kAudioAggregateDeviceTapAutoStartKey:@YES,
        @kAudioAggregateDeviceTapListKey:@[@{@kAudioSubTapUIDKey:tapUID,@kAudioSubTapDriftCompensationKey:@YES}]
    };
    rc=AudioHardwareCreateAggregateDevice((__bridge CFDictionaryRef)properties,&c->aggregate);
    if(rc!=noErr||!c->aggregate) {c->uncertain_aggregate=!c->aggregate;return false;}
    AudioStreamBasicDescription format={0};
    if(!read_property(c->aggregate,kAudioDevicePropertyStreamFormat,kAudioObjectPropertyScopeInput,&format,sizeof(format),NULL,0)||!valid_format(format)
       ||atomic_load(&c->fenced)) return false;
    mach_timebase_info_data_t timebase={0};
    if(mach_timebase_info(&timebase)!=KERN_SUCCESS||!timebase.numer||!timebase.denom) return false;
    c->host_seconds_per_tick=(double)timebase.numer/(double)timebase.denom*1e-9;
    c->channels=format.mChannelsPerFrame;c->rate=(unsigned)llround(format.mSampleRate);
    c->detector=detector_new(c->rate,c->channels);
    if(!c->detector) return false;
    c->attempted_proc=true;
    rc=AudioDeviceCreateIOProcID(c->aggregate,capture,c,&c->proc);
    if(rc!=noErr||!c->proc||atomic_load(&c->fenced)) return false;
    return true;
}
static uint32_t ack(OSStatus status) {return status==noErr?1:2;}
static void close_hardware(Capture *c) {
    // Fence before HAL calls. Retain callback memory unless Stop + DestroyIOProcID are confirmed.
    atomic_store(&c->fenced,true);
    uint32_t stopped=c->attempted_start ? (c->proc?ack(AudioDeviceStop(c->aggregate,c->proc)):3):0;
    uint32_t proc=c->proc ? ack(AudioDeviceDestroyIOProcID(c->aggregate,c->proc)) : c->attempted_proc?3:0;
    uint32_t aggregate=c->aggregate?ack(AudioHardwareDestroyAggregateDevice(c->aggregate)):c->uncertain_aggregate?3:0;
    uint32_t tap=c->tap?ack(AudioHardwareDestroyProcessTap(c->tap)):c->uncertain_tap?3:0;
    uint32_t bits=close_assessment(stopped,proc,aggregate,tap);
    c->callback_safe=(bits&1)!=0;c->close_all=(bits&2)!=0;
    if(c->callback_safe&&c->detector) {c->metrics=detector_finish(c->detector);c->detector=NULL;}
    else c->metrics.invalid=1;
}
static bool measure(Child *target,Child *other,bool want_target,bool want_other,bool exit_target,uint64_t generation,const char *label) {
    OutputDelta t0={0},o0={0},t1={0},o1={0},target_delta={0},other_delta={0};
    double began=0,finished=0;
    printf("Starting %s...\n",label);fflush(stdout);
    // Leave both outputs silent if a permission prompt stalls DeviceStart.
    if(stopping||!command(target,"OFF\n",NULL)||!command(other,"OFF\n",NULL)) return false;
    wait_ms(800); // drain previous AudioQueue buffers before opening

    Instance instance={0};
    if(!exact_instance(target,&instance)) return false;
    Session *s=session_select(generation,instance);
    Capture *c=calloc(1,sizeof(*c));
    if(!s||!c) {session_free(s);free(c);return false;}
    atomic_init(&c->fenced,false);atomic_init(&c->collecting,false);atomic_init(&c->exited,false);atomic_init(&c->malformed,false);
    dispatch_queue_t queue=dispatch_queue_create("io.github.naoya5.murmur.experiment.exit",DISPATCH_QUEUE_SERIAL);
    dispatch_source_t watch=dispatch_source_create(DISPATCH_SOURCE_TYPE_PROC,(uintptr_t)target->pid,DISPATCH_PROC_EXIT,queue);
    dispatch_semaphore_t cancelled=dispatch_semaphore_create(0);
    if(!watch) {session_free(s);free(c);return false;}
    dispatch_source_set_event_handler(watch,^{atomic_store(&c->exited,true);atomic_store(&c->fenced,true);});
    dispatch_source_set_cancel_handler(watch,^{dispatch_semaphore_signal(cancelled);});
    dispatch_activate(watch);
    uint32_t object=session_resolve(s,generation,resolve(target));
    bool ok=object!=0 && open_hardware(c,object) &&
        session_observe(s,generation,resolve(target),readback(c->tap,object),false) && !atomic_load(&c->fenced);
    if(ok) {
        c->attempted_start=true;
        ok=AudioDeviceStart(c->aggregate,c->proc)==noErr;
        ok=ok&&!stopping&&!atomic_load(&c->fenced)&&
            session_observe(s,generation,resolve(target),readback(c->tap,object),false)&&
            command(target,want_target?"ON\n":"OFF\n",NULL)&&command(other,want_other?"ON\n":"OFF\n",NULL);
        if(ok) {
            wait_ms(800);
            ok=!stopping&&!atomic_load(&c->fenced)&&session_observe(s,generation,resolve(target),readback(c->tap,object),false)
                && command(target,"STATUS\n",&t0)&&command(other,"STATUS\n",&o0);
        }
        began=now();
        if(ok) atomic_store(&c->collecting,true);
        while(ok && !stopping && now()-began<3.6) {
            if(exit_target && now()-began>=1.7) {
                ok=command(target,"STATUS\n",&t1)&&command(other,"STATUS\n",&o1);
                finished=now();
                // End the measurement window before the exit command. The separate hardware
                // fence must still be set by the OS exit watcher before close is acknowledged.
                atomic_store(&c->collecting,false);
                ok=ok&&stop_child(target);
                double until=now()+1;
                while(!atomic_load(&c->exited)&&now()<until)wait_ms(10);
                ok=ok&&atomic_load(&c->exited)&&atomic_load(&c->fenced);
                break;
            }
            if(atomic_load(&c->fenced)||!session_observe(s,generation,resolve(target),readback(c->tap,object),false)) {
                ok=false;break;
            }
            wait_ms(100);
        }
    }
    if(ok&&!exit_target) {
        ok=!atomic_load(&c->fenced)&&session_observe(s,generation,resolve(target),readback(c->tap,object),false);
    }
    if(!finished) {
        ok=ok&&command(target,"STATUS\n",&t1)&&command(other,"STATUS\n",&o1);
        finished=now();
        atomic_store(&c->collecting,false);
    }
    atomic_store(&c->fenced,true);
    ok=ok&&!stopping;
    // OFF confirmations are separate from the measurement-range counters above.
    bool played=command(other,"OFF\n",NULL);
    if(!exit_target) {
        bool target_played=command(target,"OFF\n",NULL);
        played=played&&target_played;
    }
    played=played&&output_delta(t0,t1,&target_delta)&&output_delta(o0,o1,&other_delta);
    session_fence(s,generation);
    dispatch_source_cancel(watch);
    bool watch_closed=dispatch_semaphore_wait(cancelled,dispatch_time(DISPATCH_TIME_NOW,NSEC_PER_SEC))==0;
    // A HAL call can hang. Close on a private worker and wait only 8s; never reuse on timeout.
    dispatch_semaphore_t closed=dispatch_semaphore_create(0);
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY,0),^{close_hardware(c);dispatch_semaphore_signal(closed);});
    bool returned=dispatch_semaphore_wait(closed,dispatch_time(DISPATCH_TIME_NOW,8*NSEC_PER_SEC))==0;
    bool all=returned&&watch_closed&&c->close_all;
    session_finish(s,generation,all);session_free(s);
    if(!all) {
        fprintf(stderr,"%s: QUARANTINED (HAL/exit watcher close not acknowledged)\n",label);
        // No free or further tap. Main exits after closing its own fixtures.
        return false;
    }
    Metrics m=c->metrics;
    bool malformed=atomic_load(&c->malformed);
    bool exited=atomic_load(&c->exited);
    Coverage coverage={.rate=c->rate,.exit_case=exit_target,.expected_seconds=finished-began,
        .total_gap_seconds=c->total_gap_seconds,.total_overlap_seconds=c->total_overlap_seconds,
        .max_gap_seconds=c->max_gap_seconds,.capture_frames=m.frames,.target=target_delta,.other=other_delta,
        .target_on=want_target,.other_on=want_other};
    bool enough=c->has_host&&qualifies_coverage(coverage);
    free(c);
    uint64_t target_markers=target->fixture==1?m.markers_a:m.markers_b;
    uint64_t other_windows=target->fixture==1?m.tone_windows_b:m.tone_windows_a;
    // Positive requires at least two ordered markers; negative requires both no foreign tones
    // and a low peak 20-ms RMS (not merely silence inferred from a transcript).
    bool signal=want_target?target_markers>=2:m.peak_window_rms<=0.001;
    ok=ok&&played&&!malformed&&!m.invalid&&enough&&other_windows==0&&signal&&(exit_target==exited);
    printf("%s: %s frames=%llu markers(A/B)=%llu/%llu tone-windows(A/B)=%llu/%llu peak-window-rms=%.6f duration=%.3fs max-gap=%.6fs gaps/overlap=%.6f/%.6fs emitted-target=%llu/%llu/%llu emitted-other=%llu/%llu/%llu coverage=%s close=ACK\n",
        label,ok?"SIGNAL OK (listener pending)":"FAIL/INCONCLUSIVE",(unsigned long long)m.frames,(unsigned long long)m.markers_a,
        (unsigned long long)m.markers_b,(unsigned long long)m.tone_windows_a,(unsigned long long)m.tone_windows_b,m.peak_window_rms,coverage.expected_seconds,coverage.max_gap_seconds,coverage.total_gap_seconds,coverage.total_overlap_seconds,
        (unsigned long long)target_delta.frames,(unsigned long long)target_delta.first_tone_frames,(unsigned long long)target_delta.second_tone_frames,
        (unsigned long long)other_delta.frames,(unsigned long long)other_delta.first_tone_frames,(unsigned long long)other_delta.second_tone_frames,enough?"OK":"FAILED");
    if(!ok) return false;
    // An AudioQueue write alone cannot prove the intended sounds were audible on
    // the selected output. Ask only after physical tap closure, with emitters OFF.
    bool audible_a=target->fixture==1?want_target:want_other;
    bool audible_b=target->fixture==2?want_target:want_other;
    const char *expected=audible_a?(audible_b?"AB\n":"A\n"):(audible_b?"B\n":"NONE\n");
    char heard[32];
    puts("聞こえた合成音を入力: A=低音、B=高音、AB=両方、NONE=無音（不明なら ? で中止）");
    fflush(stdout);
    bool witnessed=!stopping&&fgets(heard,sizeof(heard),stdin)&&!stopping&&!strcmp(heard,expected);
    printf("%s: %s\n",label,witnessed?"WITNESS OK":"INCONCLUSIVE: no matching listener observation");
    return witnessed;
}

int main(int argc,const char *argv[]) {
    @autoreleasepool {
        // No tap/output or permission prompt for any default invocation.
        if(argc!=2||strcmp(argv[1],"--live-synthetic-only")) {
            puts("Not run. Read MANUAL-JA.md; use --live-synthetic-only only with explicit user consent.");
            return 2;
        }
        if(@available(macOS 26.0,*)) {} else return 2;
        if(!isatty(STDIN_FILENO)) {fputs("Interactive consent required.\n",stderr);return 2;}
        puts("Synthetic A/B only. This uses a private system-audio tap, no microphone or recordings, and may show the macOS permission prompt. Close unrelated audio, use headphones. Do not change permission unless you intend to allow this test. Type START to consent:");
        char response[32];
        if(!fgets(response,sizeof(response),stdin)||strcmp(response,"START\n")) return 2;
        signal(SIGPIPE,SIG_IGN);
        // Unlike signal(), do not restart a blocking consent prompt after Ctrl+C.
        struct sigaction interrupt={.sa_handler=on_interrupt};
        sigemptyset(&interrupt.sa_mask);
        if(sigaction(SIGINT,&interrupt,NULL)||sigaction(SIGTERM,&interrupt,NULL)) return 2;
        Child a=EMPTY_CHILD,b=EMPTY_CHILD;
        bool ok=launch(1,&a)&&launch(2,&b);
        if(ok) ok=measure(&b,&a,true,false,false,1,"B positive control");
        if(ok) ok=measure(&a,&b,true,false,false,2,"A only");
        if(ok) ok=measure(&a,&b,false,true,false,3,"B only (A tap)");
        if(ok) ok=measure(&a,&b,true,true,false,4,"A+B overlap (A tap)");
        if(ok) ok=measure(&a,&b,false,false,false,5,"silence (A tap)");
        if(ok) ok=measure(&a,&b,false,true,true,6,"A exit (B continues; fence+close)");
        if(ok) {
            // A may relaunch, but no tap exists and no old state can reopen it. The new
            // fixture starts silent and is not selected until another explicit consent.
            ok=launch(1,&a);
            puts("New A fixture launched silent after old tap closure. No tap is open. Type RESELECT to explicitly authorize a new target instance (anything else ends partial test):");
            ok=ok&&!stopping&&fgets(response,sizeof(response),stdin)&&!strcmp(response,"RESELECT\n");
            if(ok) ok=measure(&a,&b,true,true,false,7,"New A explicit selection");
            if(ok) ok=measure(&b,&a,true,false,false,8,"B positive control after isolation");
        }
        bool a_closed=a.pid<=0||stop_child(&a),b_closed=b.pid<=0||stop_child(&b);
        ok=ok&&a_closed&&b_closed;
        puts(ok?"Synthetic protocol complete. This is not Zoom or browser-tab validation.":"Not passed. No production capture enabled; retry only after reviewing failure.");
        return ok?0:1;
    }
}
