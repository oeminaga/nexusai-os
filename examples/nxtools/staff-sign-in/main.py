# staff-sign-in: only people of your organisation get to the window.
#
# Set ISSUER and CLIENT_ID to your sign-in server (docs/python_api/sso.md says
# what to set up there and on the device).  With the values below the window
# shows why nobody can sign in yet.
#
# Nothing here prints: the console is logged, the window is not.
import sso
import ui

ISSUER = 'https://login.example.org'
CLIENT_ID = 'staff-sign-in'
GROUP = ''              # for example 'nurses'; empty = everybody who can sign in

try:
    user = sso.sign_in(ISSUER, CLIENT_ID, title='Staff sign-in')
    if user is None:
        text = 'Nobody signed in.'
    elif GROUP and GROUP not in user.groups:
        text = 'This account may not use the app.'
    else:
        text = 'Welcome, ' + (user.name or user.email or 'colleague')
except sso.Error as e:
    text = 'Sign-in is not possible: %s' % e

app = ui.load(r'''
window "Staff sign-in" accent=blue
  text #out "" size=l
  button "Close" on=quit
''')
app.set('out', text)
app.run()
