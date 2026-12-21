# Only inside bcapture's private PID namespace. Two Perl copies give
# the reference real comm, argv, and parent records. Each acknowledges
# exec before the next spawn and waits for EOF on its own control pipe.
use strict;
use warnings;

sub worker {
    my ($name) = @_;
    system('/bin/cp', '/usr/bin/perl', $name) == 0 or die "copy worker";
    chmod 0700, $name or die "chmod: $!";
    pipe(my $input, my $control) or die "pipe: $!";
    my $pid = open(my $ready, '-|');
    defined $pid or die "fork: $!";
    if (!$pid) {
        open STDIN, '<&', $input or die "stdin: $!";
        exec "/work/$name", '__fixture' or die "exec worker: $!";
    }
    my $ack;
    sysread($ready, $ack, 1) == 1 && $ack eq '+' or die "worker not ready";
    return ($pid, $control, $ready);
}

sub run {
    my $mode = delete $ENV{BTEST_PROCESS};
    my $cue = delete $ENV{BTEST_EXIT_ON};
    my $lines = delete $ENV{BTEST_STDOUT_LINES};
    my ($name, $peer) = ("bt$$" . "a", "bt$$" . "b");
    open my $script, '>', '__fixture' or die "create: $!";
    print $script 'syswrite STDOUT, "+"; exit(sysread(STDIN, my $buf, 1) == 0 ? 0 : 1);';
    close $script or die "write: $!";
    my ($pid, $a, $first) = worker($name);
    my ($other, $b, $second) = worker($peer);
    my %values = (name => $name, peer => $peer, parent => $$, uid => $>,
                  pid => $pid, peer_pid => $other);
    for (@ARGV) {
        s/\{(\w+)\}/$values{$1} \/\/ die "unknown worker token"/ge;
    }
    my $exit = $mode eq 'exit' || $mode eq 'exit-peer';
    unshift @ARGV, '/usr/bin/stdbuf', '-oL' if $exit;
    my $command = open(my $output, '-|');
    defined $command or die "fork command: $!";
    if (!$command) {
        exec { $ARGV[0] } @ARGV or die "exec reference: $!";
    }
    # Keep the survivor alive through the comparison. Reap the selected
    # worker before waiting for a reference that needs its PID to disappear.
    if ($exit) {
        my $line = <$output>;
        defined $line && defined $cue && $line eq $cue or die "missing exit cue";
        print $line;
        close($mode eq 'exit' ? $a : $b) or die "release: $!";
    }
    if ($mode ne 'alive') {
        my $selected = $mode eq 'exit-peer' ? $second : $first;
        close $selected;
        $? == ($exit ? 0 : $mode) or die "wrong worker status: $?";
    }
    my $n = 0;
    while (my $line = <$output>) {
        if (defined $lines) {
            next if ++$n > $lines;
            $line =~ s/^\Q$pid\E:   \/work\/\Q$name\E /{pid}:   {fixture_exe} /
                or die "unexpected map heading";
        }
        print $line;
    }
    close $output;
    my $status = $?;
    for my $worker ([$first, $a], [$second, $b]) {
        my ($ready, $control) = @$worker;
        next unless defined fileno($ready);
        close $control or die "release: $!";
        close $ready or die "survivor failed: $?";
    }
    die "reference signal" if $status & 127;
    return $status >> 8;
}

my $status = eval { run() };
if ($@) {
    warn $@;
    exit 125;
}
exit $status;
