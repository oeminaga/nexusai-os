# How the device treats this app. Guide: docs/development/app-profile.md
nxapp 1
name acme-welcome
version 1.0.0
on-exit stop         # closed by a person: the console comes back
on-crash restart     # ended with an error: start it again
end
