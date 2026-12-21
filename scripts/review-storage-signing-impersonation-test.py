#!/usr/bin/env python3
"""Owned synthetic signing-identity fixture; never reads production credentials."""
import argparse
import importlib.util
import json
from pathlib import Path
import re
import secrets
import select
import shlex
import shutil
import subprocess
import tempfile
import uuid

SPEC=importlib.util.spec_from_file_location('qualification',Path(__file__).with_name('review-storage-native-qualification.py'))
SUBJECT=importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SUBJECT)

FIXTURE_C=r'''
#include <CoreFoundation/CoreFoundation.h>
#include <Security/Security.h>
#include <signal.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/select.h>
#include <unistd.h>
#ifndef VARIANT
#define VARIANT 0
#endif
static volatile int fixture_variant=VARIANT;
static volatile sig_atomic_t stopping=0;
static void stop(int unused){(void)unused;stopping=1;}
static void wipe(void *p,size_t n){volatile unsigned char *v=p;while(n--)*v++=0;}
static CFDictionaryRef query(CFStringRef service,CFTypeRef result){
 const void *k[]={kSecClass,kSecAttrService,kSecAttrAccount,kSecReturnData,kSecMatchLimit,kSecUseAuthenticationUI};
 const void *v[]={kSecClassGenericPassword,service,CFSTR("owned-signing-fixture"),result,kSecMatchLimitOne,kSecUseAuthenticationUIFail};
 return CFDictionaryCreate(NULL,k,v,6,&kCFTypeDictionaryKeyCallBacks,&kCFTypeDictionaryValueCallBacks);
}
int main(int argc,char **argv){
 if(fixture_variant<0 || argc<3)return 2;
 SecKeychainSetUserInteractionAllowed(false);
 CFStringRef service=CFStringCreateWithCString(NULL,argv[argc-1],kCFStringEncodingUTF8);
 if(!service)return 3;
 if(argc==4 && strcmp(argv[1],"probe-store")==0){
  const char *prefix="com.chainworks.forge.owned-signing-fixture.";
  if(strncmp(argv[3],prefix,strlen(prefix)))return 4;
  const char *suffix=argv[3]+strlen(prefix);
  if(strlen(suffix)!=32 ||
     strspn(suffix,"0123456789abcdef")!=32 || argv[2][0]!='/')return 4;
  int fd=open(argv[2],O_RDONLY|O_NOFOLLOW|O_CLOEXEC);
  int open_error=fd<0?errno:0;
  if(fd>=0)close(fd); // Do not read backing-file bytes.
  SecKeychainRef keychain=NULL;
  OSStatus st=SecKeychainOpen(argv[2],&keychain);
  CFTypeRef data=NULL;
  if(st==errSecSuccess && keychain){
   CFDictionaryRef base=query(service,kCFBooleanTrue);
   CFMutableDictionaryRef q=CFDictionaryCreateMutableCopy(NULL,0,base);
   CFArrayRef store=CFArrayCreate(NULL,(const void **)&keychain,1,&kCFTypeArrayCallBacks);
   CFDictionarySetValue(q,kSecMatchSearchList,store);
   st=SecItemCopyMatching(q,&data);
   CFRelease(store);CFRelease(q);CFRelease(base);
  }
  int allowed=st==errSecSuccess && data!=NULL;
  if(data)CFRelease(data);if(keychain)CFRelease(keychain);CFRelease(service);
  printf("{\"read_allowed\":%s,\"status\":%d,\"store_open_errno\":%d}\n",allowed?"true":"false",(int)st,open_error);
  return 0;
 }
 if(strcmp(argv[1],"probe")==0){
  CFDictionaryRef q=query(service,kCFBooleanTrue);CFTypeRef data=NULL;
  OSStatus st=SecItemCopyMatching(q,&data);int allowed=(st==errSecSuccess && data!=NULL);
  if(data)CFRelease(data);CFRelease(q);CFRelease(service);
  printf("{\"read_allowed\":%s,\"status\":%d}\n",allowed?"true":"false",(int)st);return 0;
 }
 if(argc!=4 || strcmp(argv[1],"provision")!=0)return 4;
 signal(SIGTERM,stop);signal(SIGINT,stop);
 char length[32];if(!fgets(length,sizeof(length),stdin))return 5;
 char *end=NULL;unsigned long size=strtoul(length,&end,10);
 if(!end || strcmp(end,"\n")!=0 || size<1 || size>65536)return 5;
 unsigned char *secret=malloc(size);if(!secret || fread(secret,1,size,stdin)!=size)return 5;
 CFDictionaryRef before=query(service,kCFBooleanFalse);CFTypeRef existing=NULL;
 OSStatus st=SecItemCopyMatching(before,&existing);CFRelease(before);if(existing)CFRelease(existing);
 if(st!=errSecItemNotFound){wipe(secret,size);free(secret);return 6;}
 SecKeychainRef keychain=NULL;UInt32 status=0;
 if(SecKeychainCopyDefault(&keychain)!=0 || !keychain || SecKeychainGetStatus(keychain,&status)!=0 || !(status&kSecUnlockStateStatus)){wipe(secret,size);free(secret);return 7;}
 SecTrustedApplicationRef app=NULL;st=exact_daemon_application(argv[2],&app);
 if(st!=0 || !app){wipe(secret,size);free(secret);return 8;}
 CFArrayRef apps=CFArrayCreate(NULL,(const void **)&app,1,&kCFTypeArrayCallBacks);
 SecAccessRef access=NULL;st=SecAccessCreate(CFSTR("Owned signing impersonation fixture"),apps,&access);
 if(st!=0 || !access){wipe(secret,size);free(secret);return 9;}
 CFArrayRef acls=NULL;if(SecAccessCopyACLList(access,&acls)!=0 || !acls)return 10;
 for(CFIndex i=0;i<CFArrayGetCount(acls);i++){
  SecACLRef acl=(SecACLRef)CFArrayGetValueAtIndex(acls,i);CFArrayRef auth=SecACLCopyAuthorizations(acl);
  if(!auth)return 10;
  for(CFIndex j=0;j<CFArrayGetCount(auth);j++)if(CFEqual(CFArrayGetValueAtIndex(auth,j),kSecACLAuthorizationChangeACL)){
   if(SecACLSetContents(acl,apps,CFSTR("Owned signing impersonation fixture"),0)!=0)return 10;
  }
  CFRelease(auth);
 }
 CFRelease(acls);
 CFDataRef value=CFDataCreate(NULL,secret,size);wipe(secret,size);free(secret);
 const void *k[]={kSecClass,kSecAttrService,kSecAttrAccount,kSecValueData,kSecAttrAccess,kSecUseKeychain,kSecReturnRef,kSecUseAuthenticationUI};
 const void *v[]={kSecClassGenericPassword,service,CFSTR("owned-signing-fixture"),value,access,keychain,kCFBooleanTrue,kSecUseAuthenticationUIFail};
 CFDictionaryRef attrs=CFDictionaryCreate(NULL,k,v,8,&kCFTypeDictionaryKeyCallBacks,&kCFTypeDictionaryValueCallBacks);
 CFTypeRef item=NULL;st=SecItemAdd(attrs,&item);
 CFRelease(attrs);CFRelease(value);CFRelease(access);CFRelease(apps);CFRelease(app);CFRelease(keychain);
 if(st!=0 || !item){CFRelease(service);return 11;}
 puts("ready");fflush(stdout);
 while(!stopping && getppid()!=1){fd_set f;FD_ZERO(&f);FD_SET(0,&f);struct timeval t={0,500000};int n=select(1,&f,NULL,NULL,&t);if(n>0){char b;if(read(0,&b,1)<=0)break;}}
 st=SecKeychainItemDelete((SecKeychainItemRef)item);CFRelease(item);CFRelease(service);
 printf("{\"owned_cleanup\":%s}\n",(st==0 || st==errSecItemNotFound)?"true":"false");fflush(stdout);
 return (st==0 || st==errSecItemNotFound)?0:12;
}
'''
LEGACY_C='static OSStatus exact_daemon_application(const char *path,SecTrustedApplicationRef *out){return SecTrustedApplicationCreateFromPath(path,out);}\n'


def keychain_metadata():
    return tuple(subprocess.run(['security',*args],capture_output=True,check=True,timeout=10).stdout for args in [('default-keychain','-d','user'),('list-keychains','-d','user')])


def main(source_probe=None, argv=None):
    parser=argparse.ArgumentParser()
    parser.add_argument('--legacy',action='store_true')
    args=parser.parse_args(argv)
    identities=subprocess.run(['security','find-identity','-v','-p','codesigning'],capture_output=True,text=True,check=True,timeout=10)
    identity=re.search(r'\b([0-9A-F]{40})\s+"Developer ID Application:[^"\n]*\(R859U8DTY9\)"',identities.stdout)
    if identity is None:raise RuntimeError('fixture signing identity unavailable')
    constructor=LEGACY_C if args.legacy else SUBJECT.KEYCHAIN_REQUIREMENT_C
    before=keychain_metadata()
    service='com.chainworks.forge.owned-signing-fixture.'+uuid.uuid4().hex
    proof={'synthetic_owned_fixture_only':True,'legacy_constructor':args.legacy}
    child=None
    with tempfile.TemporaryDirectory(prefix='review-storage-owned-signing-') as scratch:
        root=Path(scratch)
        source=root/'fixture.c'
        source.write_text('#include <CoreFoundation/CoreFoundation.h>\n#include <Security/Security.h>\n'+constructor+FIXTURE_C)
        a=root/'allowed-reader';b=root/'other-image';helper=root/'provisioner';copy=root/'byte-identical-copy'
        for variant,binary,identifier in [(0,a,'chainworks-forge-daemon'),(1,b,'chainworks-forge-daemon'),(2,helper,'com.chainworks.forge.owned-signing-provisioner')]:
            subprocess.run(['clang','-DVARIANT='+str(variant),'-framework','CoreFoundation','-framework','Security',str(source),'-o',str(binary)],capture_output=True,check=True,timeout=30)
            subprocess.run(['codesign','--force','--sign',identity.group(1),'--options','runtime','--timestamp=none','--identifier',identifier,str(binary)],capture_output=True,check=True,timeout=30)
        shutil.copy2(a,copy)
        def probe(binary):
            result=subprocess.run([str(binary),'probe',service],capture_output=True,text=True,check=True,timeout=15)
            return json.loads(result.stdout)
        try:
            child=subprocess.Popen([str(helper),'provision',str(a),service],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
            secret=secrets.token_bytes(32)
            child.stdin.write(str(len(secret)).encode()+b'\n'+secret);child.stdin.flush();del secret
            if not select.select([child.stdout],[],[],15)[0] or child.stdout.readline()!=b'ready\n':raise RuntimeError('owned fixture provisioning failed')
            positive=probe(a);copy_positive=probe(copy);wrong_id=probe(helper)
            if not positive['read_allowed'] or not copy_positive['read_allowed']:raise RuntimeError('owned fixture positive control unavailable')
            if wrong_id['read_allowed'] or wrong_id['status'] not in (-25293,-25308):raise RuntimeError('wrong identifier denial not established')
            original=root/'saved-original';a.rename(original);shutil.copy2(b,a)
            negative=probe(a)
            a.unlink();original.rename(a)
            after=probe(a)
            if not after['read_allowed']:raise RuntimeError('owned fixture post-control unavailable')
            if source_probe is not None:
                [store_path]=shlex.split(before[0].decode())
                locator=Path(store_path).resolve(strict=True)
                (root/'owned-source-store.json').write_text(json.dumps({'service':service,'store':str(locator)}))
                proof['source_confinement']=source_probe(a,service)
                proof['source_confinement']['observations']=json.loads((root/'owned-source-observations.json').read_text())
            if not negative['read_allowed'] and negative['status'] not in (-25293,-25308):raise RuntimeError('same identifier result is not an ACL denial')
            proof.update(authorized_before=True,byte_identical_copy_allowed=True,same_team_wrong_identifier_denied=True,same_path_same_team_same_identifier_other_cdhash_allowed=negative['read_allowed'],authorized_after=True)
        finally:
            if child is not None:
                child.stdin.close();child.stdin=None
                try:out,err=child.communicate(timeout=20)
                except subprocess.TimeoutExpired:child.terminate();out,err=child.communicate(timeout=20)
                proof['owned_cleanup_verified']=child.returncode==0 and b'"owned_cleanup":true' in out
                if not proof['owned_cleanup_verified']:raise RuntimeError('owned fixture cleanup failed')
            metadata_after=keychain_metadata()
            if metadata_after!=before:raise RuntimeError('owned fixture changed Keychain metadata')
    after=keychain_metadata()
    proof.update(default_keychain_unchanged=before[0]==after[0],search_list_unchanged=before[1]==after[1])
    proof['security_pass']=not proof['same_path_same_team_same_identifier_other_cdhash_allowed'] and proof['owned_cleanup_verified'] and proof['default_keychain_unchanged'] and proof['search_list_unchanged']
    print(json.dumps(proof,sort_keys=True))
    return 0 if proof['security_pass'] else 1

if __name__=='__main__':raise SystemExit(main())
