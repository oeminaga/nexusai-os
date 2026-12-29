# test-app-sso: what an app gets.  /var/sso/issuer holds the address; the
# stand-in server decides by the client id.
import sso

ISSUER = open('/var/sso/issuer').read().strip()
for who in open('/var/sso/who').read().split():
    try:
        u = sso.sign_in(ISSUER, client_id=who, title='Ward tablet')
        print('S', who, u and (u.name, u.email, u.groups, u.subject))
    except sso.Error as e:
        print('S', who, 'Error', e)
print('done')
