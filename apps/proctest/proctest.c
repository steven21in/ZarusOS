/* Parent/child sharing test (crashpad-style): the parent makes an inheritable
   event, semaphore and pipe server end, starts itself as a child with the handle
   numbers on the command line (handle list), closes its own pipe copy, then talks
   to the child over the pipe by name. Also DuplicateHandle into/out of the child.
   Build: x86_64-w64-mingw32-gcc -O2 -o proctest.exe proctest.c */
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
#define NAME L"\\\\.\\pipe\\zarus-proc"
static const char secret[]="parent memory";
static int child(HANDLE ev, HANDLE sem, HANDLE pipe, HANDLE parent, const char *at){
  char m[32]={0}; SIZE_T got=0;
  if(ReadProcessMemory(parent,at,m,sizeof secret,&got)) printf("child: read parent memory \"%s\" (%llu bytes)\n",m,(unsigned long long)got); else printf("child: ReadProcessMemory failed %lu\n",GetLastError());
  printf("child: started, handles %p %p %p %p\n", ev, sem, pipe, parent);
  if(!SetEvent(ev)) printf("child: SetEvent failed %lu\n", GetLastError());
  LONG prev=-1; if(!ReleaseSemaphore(sem,2,&prev)) printf("child: ReleaseSemaphore failed %lu\n", GetLastError());
  printf("child: semaphore was %ld\n", prev);
  if(!ConnectNamedPipe(pipe,0) && GetLastError()!=ERROR_PIPE_CONNECTED) printf("child: ConnectNamedPipe failed %lu\n", GetLastError());
  char b[64]={0}; DWORD n=0;
  if(ReadFile(pipe,b,sizeof b-1,&n,0)) printf("child: got \"%s\"\n", b); else printf("child: read failed %lu\n", GetLastError());
  WriteFile(pipe,"pong",4,&n,0);
  /* An event of ours, put into the parent. */
  HANDLE mine=CreateEventW(0,TRUE,FALSE,0), there=0;
  if(DuplicateHandle(GetCurrentProcess(),mine,parent,&there,0,FALSE,DUPLICATE_SAME_ACCESS)){
    WriteFile(pipe,&there,sizeof there,&n,0);
    WaitForSingleObject(mine,10000)==WAIT_OBJECT_0 ? printf("child: parent set my event\n") : printf("child: my event never set\n");
  } else printf("child: DuplicateHandle to parent failed %lu\n", GetLastError());
  FlushFileBuffers(pipe);
  return 5;
}
int main(int argc, char **argv){
  setvbuf(stdout,0,_IONBF,0);
  if(argc>=7 && !strcmp(argv[1],"child"))
    return child((HANDLE)_strtoui64(argv[2],0,16),(HANDLE)_strtoui64(argv[3],0,16),(HANDLE)_strtoui64(argv[4],0,16),(HANDLE)_strtoui64(argv[5],0,16),(const char *)_strtoui64(argv[6],0,16));
  SECURITY_ATTRIBUTES sa={sizeof sa,0,TRUE};
  HANDLE ev=CreateEventW(&sa,TRUE,FALSE,0), sem=CreateSemaphoreW(&sa,0,10,0);
  HANDLE pipe=CreateNamedPipeW(NAME,PIPE_ACCESS_DUPLEX|FILE_FLAG_FIRST_PIPE_INSTANCE,PIPE_TYPE_MESSAGE|PIPE_READMODE_MESSAGE|PIPE_WAIT,1,4096,4096,0,&sa);
  HANDLE me=0; DuplicateHandle(GetCurrentProcess(),GetCurrentProcess(),GetCurrentProcess(),&me,0,TRUE,DUPLICATE_SAME_ACCESS);
  HANDLE list[4]={ev,sem,pipe,me};
  SIZE_T sz=0; InitializeProcThreadAttributeList(0,1,0,&sz);
  LPPROC_THREAD_ATTRIBUTE_LIST al=malloc(sz); InitializeProcThreadAttributeList(al,1,0,&sz);
  UpdateProcThreadAttribute(al,0,PROC_THREAD_ATTRIBUTE_HANDLE_LIST,list,sizeof list,0,0);
  STARTUPINFOEXW si={0}; si.StartupInfo.cb=sizeof si; si.lpAttributeList=al;
  wchar_t exe[MAX_PATH]; GetModuleFileNameW(0,exe,MAX_PATH);
  wchar_t cmd[600]; swprintf(cmd,600,L"\"%ls\" child %llx %llx %llx %llx %llx",exe,(unsigned long long)ev,(unsigned long long)sem,(unsigned long long)pipe,(unsigned long long)me,(unsigned long long)secret);
  PROCESS_INFORMATION pi;
  if(!CreateProcessW(exe,cmd,0,0,TRUE,EXTENDED_STARTUPINFO_PRESENT,0,0,&si.StartupInfo,&pi)){printf("CreateProcess failed %lu\n",GetLastError());return 1;}
  CloseHandle(pipe); /* the child's copy keeps the pipe */
  printf("parent: child started\n");
  printf("parent: event %s\n", WaitForSingleObject(ev,20000)==WAIT_OBJECT_0?"set by child":"NOT set");
  printf("parent: semaphore %s\n", WaitForSingleObject(sem,5000)==WAIT_OBJECT_0?"released by child":"NOT released");
  if(!WaitNamedPipeW(NAME,5000)) printf("parent: WaitNamedPipe failed %lu\n",GetLastError());
  HANDLE c=CreateFileW(NAME,GENERIC_READ|GENERIC_WRITE,0,0,OPEN_EXISTING,0,0);
  if(c==INVALID_HANDLE_VALUE){printf("parent: pipe open failed %lu\n",GetLastError());}
  else {
    DWORD n, mode=PIPE_READMODE_MESSAGE; SetNamedPipeHandleState(c,&mode,0,0);
    char b[16]={0}; if(!TransactNamedPipe(c,"ping",4,b,sizeof b-1,&n,0)) printf("parent: TransactNamedPipe failed %lu\n",GetLastError()); printf("parent: got \"%s\"\n",b);
    HANDLE theirs=0; if(ReadFile(c,&theirs,sizeof theirs,&n,0)&&n==sizeof theirs){
      if(!SetEvent(theirs)) printf("parent: SetEvent on child's event failed %lu\n",GetLastError());
    } else printf("parent: no handle from child\n");
  }
  WaitForSingleObject(pi.hProcess,20000);
  DWORD code=0; GetExitCodeProcess(pi.hProcess,&code); printf("parent: child exit %lu (5 expected)\n",code);
  return 0;
}
