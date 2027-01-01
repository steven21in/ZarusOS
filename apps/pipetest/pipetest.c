#include <windows.h>
#include <stdio.h>
#define NAME L"\\\\.\\pipe\\zarus-test"
static DWORD WINAPI client(void *arg){
  Sleep(300);
  if(!WaitNamedPipeW(NAME, 2000)) printf("client: WaitNamedPipe failed %lu\n", GetLastError());
  HANDLE c=CreateFileW(NAME,GENERIC_READ|GENERIC_WRITE,0,0,OPEN_EXISTING,0,0);
  if(c==INVALID_HANDLE_VALUE){printf("client: open failed %lu\n",GetLastError());return 1;}
  DWORD mode=PIPE_READMODE_MESSAGE; if(!SetNamedPipeHandleState(c,&mode,0,0)) printf("client: set mode failed %lu\n",GetLastError());
  DWORD n; WriteFile(c,"hello server",12,&n,0); WriteFile(c,"second",6,&n,0);
  char b[64]={0}; if(ReadFile(c,b,sizeof b,&n,0)) printf("client got %lu: %s\n",n,b); else printf("client read failed %lu\n",GetLastError());
  CloseHandle(c); return 0;}
int main(void){
  HANDLE s=CreateNamedPipeW(NAME,PIPE_ACCESS_DUPLEX|FILE_FLAG_OVERLAPPED|FILE_FLAG_FIRST_PIPE_INSTANCE,PIPE_TYPE_MESSAGE|PIPE_READMODE_MESSAGE|PIPE_WAIT,4,4096,4096,0,0);
  if(s==INVALID_HANDLE_VALUE){printf("CreateNamedPipe failed %lu\n",GetLastError());return 1;}
  HANDLE port=CreateIoCompletionPort(s,0,42,0);
  OVERLAPPED ov={0}; BOOL r=ConnectNamedPipe(s,&ov); DWORD e=GetLastError();
  printf("ConnectNamedPipe %d err %lu (997=pending)\n",r,e);
  CloseHandle(CreateThread(0,0,client,0,0,0));
  DWORD n; ULONG_PTR key; OVERLAPPED *pov;
  if(GetQueuedCompletionStatus(port,&n,&key,&pov,5000)) printf("connected: key %lu ov ok %d\n",(unsigned long)key,pov==&ov); else printf("GQCS connect failed %lu\n",GetLastError());
  Sleep(200);
  char peek[8]; DWORD avail=0,left=0; if(PeekNamedPipe(s,peek,sizeof peek,&n,&avail,&left)) printf("peek: read %lu avail %lu left %lu\n",n,avail,left); else printf("peek failed %lu\n",GetLastError());
  char b[64]={0}; OVERLAPPED o2={0};
  if(!ReadFile(s,b,sizeof b,0,&o2) && GetLastError()!=ERROR_IO_PENDING) printf("read failed %lu\n",GetLastError());
  if(GetQueuedCompletionStatus(port,&n,&key,&pov,5000)) printf("server got %lu: %s\n",n,b);
  memset(b,0,sizeof b); OVERLAPPED o3={0}; ReadFile(s,b,sizeof b,0,&o3);
  if(GetQueuedCompletionStatus(port,&n,&key,&pov,5000)) printf("server got %lu: %s\n",n,b);
  OVERLAPPED o4={0}; WriteFile(s,"hi client",9,0,&o4); GetQueuedCompletionStatus(port,&n,&key,&pov,5000);
  Sleep(500);
  memset(b,0,sizeof b); OVERLAPPED o5={0};
  BOOL rr=ReadFile(s,b,sizeof b,0,&o5); DWORD re=GetLastError();
  if(!rr && re==ERROR_IO_PENDING){ BOOL ok=GetQueuedCompletionStatus(port,&n,&key,&pov,3000); re=ok?0:GetLastError(); }
  printf("after client closed: read err %lu (109=broken pipe)\n",re);
  printf("pipe test done\n"); return 0;}
