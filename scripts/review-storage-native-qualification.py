#!/usr/bin/env python3
"""Temporary, normally discoverable credentials for an isolated native proof.

This never selects a different Keychain or changes its search list. Existing
service/account items abort the entire operation before any write. The helper
keeps direct references to only its own four new items and deletes them on EOF,
parent exit, SIGTERM or SIGINT. It never returns credential data.
"""
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import select
import re
import subprocess
import tempfile
import time

ACCOUNTS = ('review_storage_runtime', 'review_storage_runtime_connection',
            'review_storage_backup', 'review_storage_backup_connection')
REQUIREMENT = 'anchor apple generic and certificate leaf[subject.OU] = "R859U8DTY9" and identifier "chainworks-forge-daemon"'


def sign_retained_binary(binary, identity_sha1):
    """Sign the actual retained gate artifact before computing its receipt hash."""
    binary = Path(binary).resolve(strict=True)
    subprocess.run(['codesign', '--force', '--sign', identity_sha1, '--options', 'runtime',
                    '--identifier', 'chainworks-forge-daemon', str(binary)],
                   capture_output=True, check=True, timeout=30)
    subprocess.run(['codesign', '--verify', '--strict', '-R=' + REQUIREMENT, str(binary)],
                   capture_output=True, check=True, timeout=15)
    return {'signed_artifact': str(binary),
            'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest()}


def wire_entries(entries):
    if set(entries) != set(ACCOUNTS):
        raise ValueError('native qualification requires the exact four role accounts')
    result = bytearray()
    for name in ACCOUNTS:
        value = entries[name]
        if isinstance(value, str):
            value = value.encode('utf-8')
        if not isinstance(value, bytes) or not 1 <= len(value) <= 65536:
            raise ValueError('invalid native qualification credential length')
        result.extend(name.encode() + b'\n' + str(len(value)).encode() + b'\n' + value)
    return bytes(result)


@contextmanager
def normal_keychain_credentials(binary, entries):
    """Create four absent items, yield metadata only, then remove exactly those.

    Callers must provision an isolated TLS/SCRAM service and run the actual
    signed binary with MODE=packaged-app and no PROBE_KEYCHAIN override inside
    this context. This helper itself cannot grant admission or eligibility.
    """
    wire = wire_entries(entries)  # Validate all inputs before external work.
    with tempfile.TemporaryDirectory(prefix='review-storage-normal-keychain-') as scratch:
        directory = Path(scratch)
        source = directory / 'credentials.c'
        helper = directory / 'credentials'
        source.write_text(KEYCHAIN_HELPER_C)
        subprocess.run(['clang', '-framework', 'CoreFoundation', '-framework', 'Security',
                        str(source), '-o', str(helper)],
                       capture_output=True, check=True, timeout=30)
        identities = subprocess.run(['security','find-identity','-v','-p','codesigning'], capture_output=True, text=True, timeout=10, check=True)
        identity = re.search(r'\b([0-9A-F]{40})\s+"Developer ID Application:[^"\n]*\(R859U8DTY9\)"', identities.stdout)
        if identity is None:
            raise RuntimeError('native qualification signing identity unavailable')
        provisioner_id = 'chainworks-forge-review-storage-provision'
        subprocess.run(['codesign','--force','--sign',identity.group(1),'--options','runtime',
                        '--identifier',provisioner_id,str(helper)], capture_output=True, check=True, timeout=30)
        subprocess.run(['codesign','--verify','--strict','-R=' + REQUIREMENT.replace('chainworks-forge-daemon',provisioner_id),str(helper)], capture_output=True, check=True, timeout=15)
        child = subprocess.Popen([str(helper), str(Path(binary).resolve(strict=True))],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.PIPE)
        ready = False
        try:
            child.stdin.write(wire)
            child.stdin.flush()
            line = bytearray()
            ready_deadline = time.monotonic() + 15
            while len(line) < 1024 and not line.endswith(b'\n'):
                remaining = ready_deadline - time.monotonic()
                if remaining <= 0 or not select.select([child.stdout], [], [], remaining)[0]:
                    raise RuntimeError('normal Keychain provisioning did not finish in time')
                byte = os.read(child.stdout.fileno(), 1)
                if not byte:
                    break
                line.extend(byte)
            if line != b'ready same-team-denied\n':
                raise RuntimeError('normal Keychain provisioning refused: ' + line.decode(errors='replace').strip())
            ready = True
            yield {'normal_keychain': True, 'new_items': len(ACCOUNTS),
                   'existing_items_modified': False, 'search_list_changed': False,
                   'same_team_wrong_identifier_keychain_denial_verified': True}
        finally:
            # EOF tells the helper to remove only references returned by its own
            # successful SecItemAdd calls. No service-wide deletion is possible.
            if child.stdin is not None:
                child.stdin.close()
                child.stdin = None
            try:
                stdout, stderr = child.communicate(timeout=20)
            except subprocess.TimeoutExpired:
                child.terminate()
                stdout, stderr = child.communicate(timeout=20)
            if b'cleaned\n' not in stdout or (ready and child.returncode != 0):
                raise RuntimeError('normal Keychain owned-item cleanup failed; helper exit=' + str(child.returncode))


KEYCHAIN_REQUIREMENT_C = r'''
#include <CoreFoundation/CoreFoundation.h>
#include <Security/Security.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

/* Exact ABI from Apple's SecTrustedApplicationPriv.h. The description is
 * informational only, so identical signed bytes work at another pathname. */
static OSStatus exact_daemon_application(const char *path, SecTrustedApplicationRef *out) {
    typedef OSStatus (*CreateFromRequirement)(const char *, SecRequirementRef, SecTrustedApplicationRef *);
    if (!out || !path) return errSecParam;
    *out = NULL;
    CreateFromRequirement create = (CreateFromRequirement)dlsym(RTLD_DEFAULT, "SecTrustedApplicationCreateFromRequirement");
    if (!create) return errSecUnimplemented;
    CFURLRef url = CFURLCreateFromFileSystemRepresentation(NULL, (const UInt8 *)path, strlen(path), false);
    SecStaticCodeRef code = NULL;
    SecRequirementRef base = NULL, exact = NULL;
    CFDictionaryRef information = NULL;
    CFStringRef rule = NULL;
    OSStatus st = errSecParam;
    if (!url) goto finish;
    st = SecStaticCodeCreateWithPath(url, kSecCSDefaultFlags, &code);
    if (st != errSecSuccess || !code) goto finish;
    const char *product = "anchor apple generic and certificate leaf[subject.OU] = \"R859U8DTY9\" and identifier \"chainworks-forge-daemon\"";
    CFStringRef product_string = CFStringCreateWithCString(NULL, product, kCFStringEncodingUTF8);
    if (!product_string) { st = errSecAllocate; goto finish; }
    st = SecRequirementCreateWithString(product_string, kSecCSDefaultFlags, &base);
    CFRelease(product_string);
    if (st != errSecSuccess || !base) goto finish;
    st = SecStaticCodeCheckValidity(code, kSecCSStrictValidate, base);
    if (st != errSecSuccess) goto finish;
    st = SecCodeCopySigningInformation(code, kSecCSSigningInformation, &information);
    if (st != errSecSuccess || !information) goto finish;
    CFTypeRef unique = CFDictionaryGetValue(information, kSecCodeInfoUnique);
    if (!unique || CFGetTypeID(unique) != CFDataGetTypeID() || CFDataGetLength(unique) != 20) {
        st = errSecParam; goto finish;
    }
    char hash[41];
    const UInt8 *bytes = CFDataGetBytePtr(unique);
    for (size_t i=0;i<20;i++) snprintf(hash+i*2, 3, "%02x", bytes[i]);
    char expression[1024];
    int count = snprintf(expression, sizeof(expression), "%s and cdhash H\"%s\"", product, hash);
    if (count < 0 || count >= (int)sizeof(expression)) { st=errSecParam; goto finish; }
    rule = CFStringCreateWithCString(NULL, expression, kCFStringEncodingUTF8);
    if (!rule) { st=errSecAllocate; goto finish; }
    st = SecRequirementCreateWithString(rule, kSecCSDefaultFlags, &exact);
    if (st != errSecSuccess || !exact) goto finish;
    st = create("csreq://com.chainworks.forge/review-storage/exact-daemon/v1", exact, out);
finish:
    if (rule) CFRelease(rule);
    if (information) CFRelease(information);
    if (exact) CFRelease(exact);
    if (base) CFRelease(base);
    if (code) CFRelease(code);
    if (url) CFRelease(url);
    return st;
}
'''

KEYCHAIN_HELPER_C = KEYCHAIN_REQUIREMENT_C + r'''
#include <CoreFoundation/CoreFoundation.h>
#include <Security/Security.h>
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/select.h>
#include <unistd.h>

static const char *accounts[] = {"review_storage_runtime", "review_storage_runtime_connection", "review_storage_backup", "review_storage_backup_connection"};
static volatile sig_atomic_t stopping = 0;
static void wipe(void *bytes,size_t size) { volatile unsigned char *p=bytes; while(size--) *p++=0; }
static void stop(int unused) { (void)unused; stopping = 1; }
static int cleanup(SecKeychainItemRef *items) {
    int failed = 0;
    for (int i=3;i>=0;i--) if (items[i]) {
        OSStatus st = SecKeychainItemDelete(items[i]);
        if (st != errSecSuccess && st != errSecItemNotFound) {
            fprintf(stderr,"owned cleanup status=%d\n",(int)st); failed = 1;
        }
        CFRelease(items[i]); items[i]=NULL;
    }
    return failed;
}
static CFDictionaryRef query(CFStringRef account) {
    const void *keys[]={kSecClass,kSecAttrService,kSecAttrAccount,kSecReturnRef,kSecMatchLimit,kSecUseAuthenticationUI};
    const void *vals[]={kSecClassGenericPassword,CFSTR("com.chainworks.forge.review-storage"),account,kCFBooleanTrue,kSecMatchLimitOne,kSecUseAuthenticationUIFail};
    return CFDictionaryCreate(NULL,keys,vals,6,&kCFTypeDictionaryKeyCallBacks,&kCFTypeDictionaryValueCallBacks);
}
int main(int argc,char **argv) {
    if(argc!=2) return 2;
    signal(SIGTERM,stop); signal(SIGINT,stop);
    SecKeychainSetUserInteractionAllowed(false);
    SecKeychainItemRef items[4]={NULL,NULL,NULL,NULL};
    CFStringRef names[4]={NULL,NULL,NULL,NULL};
    unsigned char *values[4]={NULL,NULL,NULL,NULL};
    size_t sizes[4]={0,0,0,0};
    int result=1; OSStatus st=0; SecKeychainRef keychain=NULL;
    for(int i=0;i<4;i++) {
        char name[128], length[32];
        if(!fgets(name,sizeof(name),stdin) || !strchr(name,'\n')) goto finish;
        name[strcspn(name,"\n")]=0;
        if(strcmp(name,accounts[i])!=0 || !fgets(length,sizeof(length),stdin)) goto finish;
        char *end=NULL; unsigned long n=strtoul(length,&end,10);
        if(!end || strcmp(end,"\n")!=0 || n<1 || n>65536) goto finish;
        sizes[i]=(size_t)n; values[i]=malloc(sizes[i]);
        if(!values[i] || fread(values[i],1,sizes[i],stdin)!=sizes[i]) goto finish;
        names[i]=CFStringCreateWithCString(NULL,name,kCFStringEncodingUTF8);
        if(!names[i]) goto finish;
    }
    // Check the whole normal search list before creating the first item.
    for(int i=0;i<4;i++) {
        CFDictionaryRef q=query(names[i]); CFTypeRef old=NULL;
        st=SecItemCopyMatching(q,&old); CFRelease(q);
        if(old) CFRelease(old);
        if(st!=errSecItemNotFound) { printf("refused-existing-or-unavailable account=%s status=%d\n",accounts[i],(int)st); fflush(stdout); goto finish; }
    }
    st=SecKeychainCopyDefault(&keychain);
    UInt32 status=0;
    if(st!=errSecSuccess || !keychain || SecKeychainGetStatus(keychain,&status)!=errSecSuccess || !(status & kSecUnlockStateStatus)) goto finish;
    CFArrayRef search=NULL;
    if(SecKeychainCopySearchList(&search)!=errSecSuccess || !search) goto finish;
    Boolean listed=CFArrayContainsValue(search,CFRangeMake(0,CFArrayGetCount(search)),keychain); CFRelease(search);
    if(!listed) goto finish;
    for(int i=0;i<4;i++) {
        SecTrustedApplicationRef app=NULL;
        st=exact_daemon_application(argv[1],&app);
        if(st!=errSecSuccess || !app) goto finish;
        CFArrayRef apps=CFArrayCreate(NULL,(const void **)&app,1,&kCFTypeArrayCallBacks);
        CFStringRef descriptor=i>=2 ? CFSTR("Chainworks Forge review-storage backup") : CFSTR("Chainworks Forge review-storage runtime");
        SecAccessRef access=NULL; st=SecAccessCreate(descriptor,apps,&access);
        if(st!=errSecSuccess || !access) { CFRelease(apps); CFRelease(app); goto finish; }
        CFArrayRef acls=NULL;
        if(SecAccessCopyACLList(access,&acls)!=errSecSuccess || !acls) { CFRelease(access); CFRelease(apps); CFRelease(app); goto finish; }
        for(CFIndex j=0;j<CFArrayGetCount(acls);j++) {
            SecACLRef acl=(SecACLRef)CFArrayGetValueAtIndex(acls,j);
            CFArrayRef auths=SecACLCopyAuthorizations(acl);
            if(auths) {
                for(CFIndex k=0;k<CFArrayGetCount(auths);k++) if(CFEqual(CFArrayGetValueAtIndex(auths,k),kSecACLAuthorizationChangeACL)) {
                    st=SecACLSetContents(acl,apps,descriptor,0);
                    if(st!=errSecSuccess) { CFRelease(auths); CFRelease(acls); CFRelease(access); CFRelease(apps); CFRelease(app); goto finish; }
                }
                CFRelease(auths);
            }
        }
        CFRelease(acls);
        CFDataRef value=CFDataCreate(NULL,values[i],(CFIndex)sizes[i]);
        const void *keys[]={kSecClass,kSecAttrService,kSecAttrAccount,kSecValueData,kSecAttrAccess,kSecUseKeychain,kSecReturnRef,kSecUseAuthenticationUI};
        const void *vals[]={kSecClassGenericPassword,CFSTR("com.chainworks.forge.review-storage"),names[i],value,access,keychain,kCFBooleanTrue,kSecUseAuthenticationUIFail};
        CFDictionaryRef attrs=CFDictionaryCreate(NULL,keys,vals,8,&kCFTypeDictionaryKeyCallBacks,&kCFTypeDictionaryValueCallBacks);
        CFTypeRef item=NULL; st=SecItemAdd(attrs,&item);
        CFRelease(attrs); CFRelease(value); CFRelease(access); CFRelease(apps); CFRelease(app);
        if(st!=errSecSuccess || !item) { if(item) CFRelease(item); fprintf(stderr,"create status=%d\n",(int)st); goto finish; }
        items[i]=(SecKeychainItemRef)item;
        // Clear the input buffer as soon as the OS has consumed it.
        wipe(values[i],sizes[i]);
        // The provisioner is signed by the same team under a different
        // identifier. Its partition may match; the daemon-only read ACL must
        // still refuse it, even while it owns a direct reference.
        const void *readkeys[]={kSecValueRef,kSecReturnData,kSecUseAuthenticationUI};
        const void *readvals[]={items[i],kCFBooleanTrue,kSecUseAuthenticationUIFail};
        CFDictionaryRef readq=CFDictionaryCreate(NULL,readkeys,readvals,3,&kCFTypeDictionaryKeyCallBacks,&kCFTypeDictionaryValueCallBacks);
        CFTypeRef denied_data=NULL; st=SecItemCopyMatching(readq,&denied_data); CFRelease(readq);
        int unexpected=(st!=errSecAuthFailed && st!=errSecInteractionNotAllowed) || denied_data!=NULL;
        if(denied_data)CFRelease(denied_data);
        if(unexpected) { fprintf(stderr,"same-team wrong-identifier read unexpectedly allowed\n"); goto finish; }
    }
    puts("ready same-team-denied"); fflush(stdout);
    // EOF on the parent pipe, a signal or a dead parent ends the ownership.
    // select keeps this responsive without reading any further credentials.
    while(!stopping && getppid()!=1) {
        fd_set readfds; FD_ZERO(&readfds); FD_SET(STDIN_FILENO,&readfds);
        struct timeval wait={0,500000};
        int available=select(STDIN_FILENO+1,&readfds,NULL,NULL,&wait);
        if(available>0) { char byte; if(read(STDIN_FILENO,&byte,1)<=0) break; }
        else if(available<0 && errno!=EINTR) break;
    }
    result=0;
finish:
    int cleanup_failed=cleanup(items);
    if(cleanup_failed) result=3;
    for(int i=0;i<4;i++) { if(names[i]) CFRelease(names[i]); if(values[i]) { wipe(values[i],sizes[i]); free(values[i]); } }
    if(keychain) CFRelease(keychain);
    if(result!=0) { puts("failed provisioning"); fflush(stdout); }
    if(!cleanup_failed) { puts("cleaned"); fflush(stdout); }
    return result;
}
'''
