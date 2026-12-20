use strict; use warnings;
my @xs;
for (my $i = 0; $i < 20000; $i += 1) { push @xs, $i; }
my $s = 0;
for (my $i = 0; $i < 20000; $i += 1) { $s += $xs[$i]; }
print "$s\n";
