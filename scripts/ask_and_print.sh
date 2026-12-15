#!/usr/bin/env bash
set -euo pipefail

read -r -p "Enter your name: " name
read -r -p "Enter your age: " age
read -r -p "Enter your city: " city

echo
echo "You entered:"
echo "Name: $name"
echo "Age: $age"
echo "City: $city"
