#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(int argc, char **argv){
  if (argc != 2 || chdir(argv[1])) return 2;
  sleep(1);
  pid_t child = fork();
  if (child < 0) return 3;
  if (!child) sleep(3);
  const char *role = child ? "parent" : "child";
  char key[96],alt[96],absent[96],data[6] = {0};
  snprintf(key,sizeof key,"p117-original-%s",role);
  snprintf(alt,sizeof alt,"p117-renamed-%s",role);
  snprintf(absent,sizeof absent,"p117-never-created-%s",role);
  struct stat st;
  if (stat(absent,&st)!=-1 || errno!=ENOENT) return 4;
  int fd=open(key,O_CREAT|O_EXCL|O_WRONLY,0600);
  if (fd < 0 || write(fd,"hello",5)!=5 || close(fd)) return 5;
  if (rename(key,alt)) return 6;
  fd=open(alt,O_RDONLY);
  if(fd<0||read(fd,data,5)!=5||strcmp(data,"hello")||close(fd)||unlink(alt))return 7;
  printf("%s %d parent_pid=%d missing_stat=ENOENT operations=6\n",role,getpid(),getppid());
  fflush(stdout);
  if(!child){sleep(2);return 0;}
  int status;
  if(waitpid(child,&status,0)<0||status!=0)return 8;
  sleep(2);
  return 0;
}
