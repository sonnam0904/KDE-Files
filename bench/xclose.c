#include <X11/Xlib.h>
#include <stdlib.h>
int main(int c,char**v){Display*d=XOpenDisplay(0);Window w=strtoul(v[1],0,0);XEvent e={0};
e.xclient.type=ClientMessage;e.xclient.window=w;e.xclient.message_type=XInternAtom(d,"_NET_CLOSE_WINDOW",0);
e.xclient.format=32;e.xclient.data.l[0]=CurrentTime;e.xclient.data.l[1]=2;
XSendEvent(d,DefaultRootWindow(d),0,SubstructureRedirectMask|SubstructureNotifyMask,&e);XFlush(d);XCloseDisplay(d);}
