#!/usr/bin/perl
# A stand-in browser that speaks the DevTools pipe on descriptors 3 and 4. The page
# it renders is what the shell script beside it, "$0.sh", prints; the script sees the
# browser's arguments and this file's path as its own. If "$0.final" exists, the page
# ends up at the URL in it, and if "$0.unsettled" does, it never stops moving.
use strict;
use warnings;
open(my $in, '<&=', 3) or die "no descriptor 3";
open(my $out, '>&=', 4) or die "no descriptor 4";
sub emit { my $m = "$_[0]\0"; my $at = 0;
    while ($at < length $m) { $at += syswrite($out, $m, length($m) - $at, $at) // die } }
sub event { emit(qq({"method":"$_[0]","sessionId":"S","params":$_[1]})) }
sub slurp { open(my $f, '<', $_[0]) or return undef; local $/; my $all = <$f>; return $all }
sub quoted { my $s = shift; $s =~ s/([\\"])/\\$1/g;
    $s =~ s/([\x00-\x1f])/sprintf('\\u%04x', ord $1)/ge; return qq("$s") }
my $url;
local $/ = "\0";
while (defined(my $command = <$in>)) {
    my ($id) = $command =~ /"id":(\d+)/;
    my ($method) = $command =~ /"method":"([^"]+)"/;
    my $result = '{}';
    if ($method eq 'Target.getTargets') {
        $result = '{"targetInfos":[{"targetId":"T","type":"page"}]}';
    } elsif ($method eq 'Target.attachToTarget') {
        $result = '{"sessionId":"S"}';
    } elsif ($method eq 'Page.getFrameTree') {
        $result = '{"frameTree":{"frame":{"id":"F"}}}';
    } elsif ($method eq 'Page.createIsolatedWorld') {
        $result = '{"executionContextId":1}';
    } elsif ($method eq 'Page.navigate') {
        ($url) = $command =~ /"url":"([^"]*)"/;
        my $final = slurp("$0.final") // $url;
        chomp $final;
        emit(qq({"id":$id,"result":{"frameId":"F","loaderId":"L"}}));
        event('Page.frameStartedNavigating', '{"frameId":"F","loaderId":"L","navigationType":"differentDocument"}');
        event('Network.requestWillBeSent', qq({"requestId":"L","type":"Document","frameId":"F","request":{"url":"$url"}}));
        event('Network.responseReceived', '{"requestId":"L","type":"Document","frameId":"F","response":{"status":200,"headers":{}}}');
        event('Page.frameNavigated', qq({"frame":{"id":"F","loaderId":"L","url":"$final"}}));
        event('Page.lifecycleEvent', '{"frameId":"F","loaderId":"L","name":"load"}');
        next;
    } elsif ($method eq 'Runtime.evaluate') {
        open(my $script, '-|', '/bin/sh', '-c', slurp("$0.sh"), $0, @ARGV) or die;
        my $html = do { local $/; <$script> } // '';
        close $script;
        emit(qq({"id":$id,"result":{"result":{"value":{"html":) . quoted($html) . '}}}}');
        if (-e "$0.unsettled") {
            event('Page.javascriptDialogOpening', '{"type":"alert"}') for 1 .. 21;
        } else {
            event('Emulation.virtualTimeBudgetExpired', '{}');
        }
        next;
    }
    emit(qq({"id":$id,"result":$result}));
}
