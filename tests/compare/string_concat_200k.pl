use strict; use warnings;
my $s = "";
for (my $i = 0; $i < 200000; $i += 1) { $s = $s . "x"; }
print length($s), "\n";
