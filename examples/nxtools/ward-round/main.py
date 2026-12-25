# ward-round: one patient, two buttons.
#
#   Ask    reads the last potassium from the hospital's records
#   Send   hands the readings of one device to the device's own panel, where a
#          clinician signs in, sees patient and values, and types yes
#
# Both need a signed app that an Admin approved for the server.  This copy is
# unsigned, so each button shows the reason until you have done the steps in
# docs/development/app-medical-access.md.  Try it with made-up patients.
#
# Nothing here prints: the console is logged, the window is not.
import records
import results
import ui

ASK_AT = 'ehr'          # a name from `medical remote list`
SEND_TO = 'ehr-main'    # a name from `medical send list`
LABEL = 'Oximeter-4'    # a label from `medical send list`

app = ui.load(r'''
window "Ward round" accent=blue
  row
    input #id "Patient id" max=64
    input #family "Family name" max=64
    input #birth "Birth date, like 1980-01-31" max=10
  row
    button "Last potassium" on=ask
    button "Send readings" on=send
    button "Close" on=quit
  list #out rows=16 size=s
''')


def show(lines):
    """Every line in full: a row of the list holds 64 bytes, so wrap at 60."""
    rows = []
    for line in lines:
        row = ''
        for word in line.split():
            while len(word) > 58:
                rows.append(row)
                row, word = ' ' + word[:58], word[58:]
            if row and len(row) + len(word) >= 60:
                rows.append(row)
                row = ' '
            row += (' ' if row else '') + word
        rows.append(row)
    if len(rows) > 64:
        rows = rows[:63] + ['(more lines are not shown)']
    app.set('out', '\n'.join(rows))


def patient():
    return [app.get(i).strip() for i in ('id', 'family', 'birth')]


@app.on('ask')
def ask(ev):
    pid, family, birth = patient()
    if not (pid and family and birth):
        return show(['Fill in id, family name and birth date.'])
    question = 'Last potassium of ' + family + ', patient=' + pid + ', born ' + birth + '?'
    try:
        r = records.ask(question, server=ASK_AT)
    except (records.NotAllowed, records.Unavailable, ValueError) as e:
        return show([str(e)])
    # Notes and records belong beside the answer: a person compares.  Notes
    # first, because a long list of records is cut at the end.
    show([r.answer or 'No answer', r.patient or 'No patient found'] + r.notes + r.records)


@app.on('send')
def send(ev):
    pid, family, birth = patient()
    try:
        found = [d for d in results.offered(SEND_TO) if d.label == LABEL and d.readings]
        if not found:
            return show(['No readings of ' + LABEL + ' from the last 15 minutes.'])
        out = results.send(SEND_TO, patient=pid, family=family, birth=birth,
                           device=found[0].device, readings=[r.n for r in found[0].readings])
    except (results.NotAllowed, results.NotOffered, ValueError) as e:
        return show([str(e)])
    if out.outcome == 'unknown':
        # It may have arrived.  Never send again: a clinician looks first.
        return show(['Not confirmed. Check the EHR, then settle it at the console (medical send status).',
                     out.why])
    show([out.outcome, out.why])


app.run()
