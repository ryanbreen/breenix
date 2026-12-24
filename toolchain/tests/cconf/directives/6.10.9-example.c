#pragma cconf_feed from "lower\paper"
_Pragma ( "cconf_feed from \"lower\\paper\"" )
#define FEED(tray) OPERATE(cconf_feed from #tray)
#define OPERATE(words) _Pragma(#words)
FEED( lower\paper )
