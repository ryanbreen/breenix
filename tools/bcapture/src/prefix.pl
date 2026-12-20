# Close the reader in the container. Closing Docker's stdout would only
# disconnect the client, leaving an unbounded producer running.
use strict;
use warnings;
my $left = shift;
my $pid = open(my $pipe, '-|');
defined $pid or die "fork: $!";
if (!$pid) {
    $SIG{PIPE} = 'DEFAULT';
    exec { $ARGV[0] } @ARGV or die "exec: $!";
}
while ($left) {
    my $count = sysread($pipe, my $chunk, $left);
    defined $count or die "read: $!";
    last unless $count;
    print $chunk or die "write: $!";
    $left -= $count;
}
close $pipe;
my $status = $?;
# Reserve 141 for a genuine SIGPIPE. Reject other signals and launch errors.
exit 141 if $status == 13;
exit 125 if ($status & 127) || ($status >> 8) > 123;
exit ($status >> 8);
