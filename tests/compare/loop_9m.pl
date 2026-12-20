use strict; use warnings;
my $s = 0;
for (my $i = 0; $i < 9000000; $i += 1) { $s += $i; }
print "$s\n";
