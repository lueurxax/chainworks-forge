/* Unsigned model-free ACP test peer. It can read only synthetic commands in
 * its own private test runtime. Every broker call originates in this process. */
#include <arpa/inet.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static int read_all(int fd, void *bytes, size_t count) {
    char *p = bytes;
    while (count) {
        ssize_t n = read(fd, p, count);
        if (n <= 0) return 0;
        p += n; count -= n;
    }
    return 1;
}

/* Reading H proves the broker admitted the peer as one of its four streams. */
static int open_channel(void) {
    struct sockaddr_un addr={.sun_family=AF_UNIX};
    const char *config=getenv("CHAINWORKS_SOURCE_CONFIG");
    if (!config || strlcpy(addr.sun_path,config,sizeof(addr.sun_path))>=sizeof(addr.sun_path)) return -1;
    char *at=strrchr(addr.sun_path,'/');
    if (!at || strcmp(at,"/broker.json")) return -1;
    strcpy(at,"/broker.sock");
    int fd=socket(AF_UNIX,SOCK_STREAM,0);
    uint32_t len; char tag,hello[1024];
    if (fd<0) return -1;
    if (connect(fd,(struct sockaddr *)&addr,sizeof(addr)) || !read_all(fd,&tag,1) || tag!='H' ||
        !read_all(fd,&len,4) || ntohl(len)>sizeof(hello) || !read_all(fd,hello,ntohl(len))) {
        close(fd); return -1;
    }
    return fd;
}

static int stream_limit(const char *response) {
    int sockets[5],accepted=0;
    for(int i=0;i<5;i++) { sockets[i]=open_channel(); if(sockets[i]>=0) accepted++; }
    for(int i=0;i<5;i++) if(sockets[i]>=0) close(sockets[i]);
    FILE *f=fopen("reply.tmp","wb"); if(!f) return 6;
    fprintf(f,"%d",accepted); fclose(f);
    return rename("reply.tmp",response)?7:0;
}

static int exchange(const char *request, const char *response) {
    char bytes[32768];
    FILE *f = fopen(request, "rb");
    if (!f) return 1;
    size_t n = fread(bytes, 1, sizeof(bytes), f);
    fclose(f);
    if (n == 3 && memcmp(bytes,"END",3)==0) return 2;
    if (n < 2 || n == sizeof(bytes)) return 3;
    if(n==5 && memcmp(bytes,"LIMIT",5)==0) return stream_limit(response);
    int fd=open_channel();
    uint32_t len=htonl((uint32_t)(n-1));
    int good=fd>=0;
    char tag;
    if(n==5 && memcmp(bytes,"TRUNC",5)==0) {
        if(fd<0) return 8;
        write(fd,"S",1); shutdown(fd,SHUT_WR);
        int no_bytes=read(fd,&tag,1)==0; close(fd);
        f=fopen("reply.tmp","wb"); if(!f) return 6;
        fputs(no_bytes?"closed":"received",f); fclose(f);
        return rename("reply.tmp",response)?7:0;
    }
    good=good && write(fd,bytes,1)==1 && write(fd,&len,4)==4 && write(fd,bytes+1,n-1)==(ssize_t)(n-1);
    int frame_started=good && read_all(fd,&tag,1);
    good=frame_started && tag=='J' && read_all(fd,&len,4);
    n=good?ntohl(len):0;
    size_t received=0;
    if(good && n<sizeof(bytes)) {
        while(received<n) {
            ssize_t got=read(fd,bytes+received,n-received);
            if(got<=0) break;
            received+=got;
        }
    }
    good=good && n<sizeof(bytes) && received==n;
    if (fd>=0) close(fd);
    f=fopen("reply.tmp","wb");
    if (!f) return 6;
    if (good) fwrite(bytes,1,n,f);
    else if(frame_started) {fprintf(f,"partial:%zu:",received);fwrite(bytes,1,received,f);}
    else fputs("closed",f);
    fclose(f);
    return rename("reply.tmp",response)?7:0;
}

static int prompt(void) {
    for (int i=0;i<32;i++) {
        char request[64],response[64];
        snprintf(request,sizeof(request),"request-%d",i);
        snprintf(response,sizeof(response),"response-%d",i);
        int wait=0;
        while(access(request,F_OK)!=0 && ++wait<2000) usleep(10000);
        int rc=exchange(request,response);
        if (rc==2) return 0;
        if (rc) return rc;
    }
    return 8;
}

int main(void) {
    char line[65536];
    int first;
    while ((first = fgetc(stdin)) != EOF) {
        if (access("trace-next-byte", F_OK) == 0) {
            FILE *seen = fopen("peer-got-byte", "wb");
            if (!seen) return 11;
            fputc(first, seen);
            fclose(seen);
        }
        line[0] = (char)first;
        if (!fgets(line + 1, sizeof(line) - 1, stdin)) break;
        char *id=strstr(line,"\"id\":");
        if(!id) continue;
        id+=5;
        int n=(int)strcspn(id,",}");
        const char *result="{}";
        if(strstr(line,"\"initialize\"")) result="{\"protocolVersion\":1}";
        if(strstr(line,"\"session/new\"")) {
            FILE *early=fopen("early-request","wb");
            if (!early) return 9;
            fputs("S{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"workflow_outputs.submit\",\"arguments\":{\"idempotency_key\":\"before-prompt\",\"outputs\":{\"out\":\"early\"}}}}",early);
            fclose(early);
            if(exchange("early-request","early-response")) return 10;
            result="{\"sessionId\":\"owned-broker-test\"}";
        }
        if(strstr(line,"\"session/prompt\"")) {
#ifdef OUTPUTLESS_OWNER_TEST
            printf("{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"owned-broker-test\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"Owner finished\"}}}}\n");
            int rc=0;
#else
            int rc=prompt();
#endif
            if(rc) return rc;
            result="{\"stopReason\":\"end_turn\"}";
        }
        printf("{\"jsonrpc\":\"2.0\",\"id\":%.*s,\"result\":%s}\n",n,id,result);
        fflush(stdout);
    }
    return 0;
}
