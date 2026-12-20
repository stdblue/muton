xs = []
i = 0
while i < 20000:
    xs.append(i)
    i += 1
s = 0
i = 0
while i < 20000:
    s += xs[i]
    i += 1
print(s)
